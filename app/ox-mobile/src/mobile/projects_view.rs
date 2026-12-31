//! Home and the project screens for a host that stores defined projects.
//!
//! The host owns every definition. These screens list what the host last
//! reported, send one `ProjectEdit` at a time over the paired link, and show
//! the host's answer: the saved projects, or its sentence when it refuses.
use super::{
    Mobile, RoutePick, Screen, SessionOpen, button, column, keyboard,
    route_selector::{ActionMode, RouteCallback},
    scroll,
    scroll_rows::mobile_list,
};
use crate::{
    arcade::{self, Palette, Tone},
    catalog, code_copy,
    defined_projects::{self as defined, Recent, RecentRow, RulesDraft},
    keyboard_on_tap,
    launch_cache::{LaunchCache, SavedDirectory, SavedSupport},
    new_thread_route::{self as new_thread, Start},
    remote, route_picker,
    session_tree::{self, FoldState, ParentLookup, Role, TreeRow},
};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputState},
};
use ox_desk_core::{
    desktop_behavior::WorkerApprovals,
    host_protocol::{Project, ProjectEdit, ProjectResults, Scope, SessionStart, SessionView},
    modes::Level,
    projects,
    runtime::Route,
};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
    rc::Rc,
};

impl Recent {
    pub(super) fn cartridge(&self) -> ox_desk_core::cartridge::Cartridge {
        if self.role.is_subordinate() {
            ox_desk_core::cartridge::Cartridge::Worker
        } else {
            arcade::cartridge_for_route(&self.scope.route)
        }
    }

    fn role_caption(&self, app: &Mobile) -> Option<String> {
        let role = self.role.eyebrow()?;
        let friendly = app.linked_lead_label(self.parent.as_ref());
        Some(match friendly.as_ref().or(self.parent_hint.as_ref()) {
            Some(parent) => format!("{role} · {parent}"),
            None => role,
        })
    }
}

/// One text field and the subscription that shows the phone keyboard for it.
pub(super) struct Field {
    input: Entity<InputState>,
    _keyboard: Subscription,
}

impl Field {
    pub(super) fn new(
        placeholder: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) -> Self {
        let (placeholder, value) = (placeholder.to_owned(), value.to_owned());
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(value)
        });
        let keyboard = cx.subscribe_in(&input, window, |_, _, event, window, cx| {
            keyboard(event, window, cx);
            cx.notify();
        });
        Self {
            input,
            _keyboard: keyboard,
        }
    }

    pub(super) fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub(super) fn set(&self, text: String, window: &mut Window, cx: &mut Context<Mobile>) {
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    pub(super) fn view(&self, cx: &App) -> impl IntoElement + use<> {
        keyboard_on_tap(
            Input::new(&self.input).min_h(px(arcade::TOUCH_TARGET)),
            self.input.read(cx).focus_handle(cx),
        )
    }
}

/// The open project's name and repository fields.
struct DetailForm {
    project: String,
    name: Field,
    repository: Field,
    /// The values the fields opened with; only a changed field is sent.
    opened_name: String,
    opened_repository: Option<String>,
}

/// The open project's worker rules. Choices live in `draft`; text fields are
/// read into it when the rules are saved.
struct RulesForm {
    project: String,
    draft: RulesDraft,
    /// The rules as the form opened, so a save applies only what was changed.
    opened: RulesDraft,
    placement_default: Field,
    placement_os: Field,
    background_placement: Field,
    result_days: Field,
    max_minutes: Field,
    max_per_parent: Field,
    named: Vec<(Field, Field)>,
}

struct NewForm {
    name: Field,
    repository: Field,
    folders: Vec<PathBuf>,
}

/// What the folder browser adds its folder to.
#[derive(Clone, PartialEq, Eq)]
enum Pick {
    NewProject,
    Project(String),
}

#[derive(Default)]
enum History {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed(String),
}

/// Where the phone goes once the host has saved an edit.
enum After {
    /// Stay, with the saved part of the open project's forms showing what the
    /// host has now. The other parts keep what was typed.
    Stay(Saved),
    /// Back to Home with a short notice.
    Home(String),
    /// Open the project the host created.
    Created,
    /// Show what the repair did, then read the list again.
    Repaired,
}

/// The form of the open project an edit saved.
#[derive(Clone, Copy)]
enum Saved {
    Name,
    Repository,
    WorkerRules,
    /// A choice that saves as it is tapped and has no form.
    Choice,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RulesRoutePicker {
    Default,
    Allowed,
}

#[derive(Clone)]
pub(super) enum PendingMobileHooks {
    CreateWorktree {
        name: Option<String>,
        operation_id: String,
        hooks: Vec<ox_desk_core::host_protocol::HookApprovalPrompt>,
    },
    RemoveWorktree {
        path: PathBuf,
        force: bool,
        operation_id: String,
        hooks: Vec<ox_desk_core::host_protocol::HookApprovalPrompt>,
    },
    StartWorktreeThread {
        source: PathBuf,
        chosen: Option<Route>,
        report: Option<ox_desk_core::error_report::ErrorReport>,
        operation_id: String,
        hooks: Vec<ox_desk_core::host_protocol::HookApprovalPrompt>,
    },
    ProjectAction {
        project_folder: PathBuf,
        action_name: String,
        action_label: String,
        prompt: ox_desk_core::host_protocol::HookApprovalPrompt,
    },
}

#[derive(Default)]
pub(super) struct ProjectsUi {
    open: Option<String>,
    /// The Project Hub's settings view: folders, rename, worker rules, pin, delete.
    pub(super) show_settings: bool,
    detail: Option<DetailForm>,
    rules: Option<RulesForm>,
    rules_picker: Option<RulesRoutePicker>,
    new_form: Option<NewForm>,
    pick: Option<Pick>,
    /// The folder "Add folder to project…" adds.
    joining: Option<PathBuf>,
    history: Vec<(Scope, SessionView)>,
    /// Only sessions with lineage evidence need an index alongside the saved catalog.
    saved_lineage: HashMap<Scope, HashMap<String, (Role, Option<ParentLookup>)>>,
    home_list: super::scroll_rows::ScrollRows<HomeKey>,
    home_rows: Option<HomeRows>,
    /// De-duplicated and ordered once per catalog/history revision. A keystroke
    /// only rebuilds the visible indexes into these host-local sessions.
    activity_revision: Option<u64>,
    activity: Vec<Recent>,
    /// Counts each rebuild of `activity`, so the All hosts overview knows
    /// when to select its rows again.
    activity_generation: u64,
    fold: FoldState,
    show_other_workers: bool,
    project_list: super::scroll_rows::ScrollRows<HomeKey>,
    project_rows: Option<ProjectRows>,
    history_state: History,
    history_task: Option<Task<()>>,
    history_epoch: u64,
    activity_actions: Option<(Scope, String)>,
    /// Activity threads shown, beyond the first page.
    shown: usize,
    /// Whether the host could read its projects file, and the last repair's notes.
    health: defined::FileHealth,
    /// The route picker's "Use as default for new threads" toggle, cleared each
    /// time the picker opens.
    pub(super) make_default: bool,
    /// The one default-route edit in flight. It has its own slot so it can run
    /// while the picked route's conversation opens.
    default_task: Option<Task<()>>,
    /// The open project's worktrees, and a removal awaiting confirmation.
    worktrees: Vec<ox_desk_core::host_protocol::WorktreeInfo>,
    worktrees_for: Option<String>,
    worktrees_generation: u64,
    worktrees_task: Option<Task<()>>,
    worktree_name: Option<Field>,
    /// Why the listing failed; cleared by the next successful listing.
    worktree_error: Option<String>,
    /// Why the last removal failed; kept until the next removal, so the reload
    /// that follows a failure does not wipe the explanation.
    worktree_action_error: Option<String>,
    /// The worktree just made here, offered as the place for a new thread.
    worktree_created: Option<PathBuf>,
    confirming_worktree: Option<PathBuf>,
    pub(super) pending_hooks: Option<PendingMobileHooks>,
    pub(super) hook_details_expanded: bool,
    action_notice: Option<(Tone, String)>,
    /// When the host last answered with the Home on screen, while that saved
    /// copy is shown in place of the host's own replies.
    saved_at: Option<i64>,
    /// The host's own directory and history have arrived since this host was
    /// adopted. Until both have, Home shows what was saved.
    directory_fresh: bool,
    history_fresh: bool,
    /// Launch asks for the history beside the directory, so the directory's
    /// arrival does not ask a second time unless that read failed.
    launch_history: crate::launch_cache::LaunchHistory,
    /// Home was saved once the host's catalog was first in. Later catalog
    /// restarts, as when leaving Home and coming back, do not save again.
    catalog_saved: bool,
    saved_read: Option<Task<()>>,
    save: Option<Task<()>>,
}

#[derive(PartialEq, Eq)]
enum HomeKey {
    Section(&'static str),
    Project(String),
    Folder(PathBuf),
    Recent(Scope, String),
}

struct ProjectRows {
    project: String,
    revision: u64,
    rows: Vec<RecentRow>,
}

impl RecentRow {
    fn key(&self) -> HomeKey {
        match self {
            Self::Section(label, _) => HomeKey::Section(label),
            Self::Thread(node) => HomeKey::Recent(node.key.0.clone(), node.key.1.clone()),
            Self::OtherWorkers { .. } => HomeKey::Section("OTHER WORKERS"),
        }
    }
}

struct HomeRows {
    revision: u64,
    rows: Vec<HomeRow>,
    /// Starts of lead families so paging never cuts off an expanded worker.
    family_starts: Vec<usize>,
    /// Rows that offer to put their folder in a project: the first thread of
    /// each folder no project owns.
    project_offers: HashSet<usize>,
    query: gpui::SharedString,
}

enum HomeRow {
    Section(&'static str, Option<usize>),
    Project(Project, catalog::ProjectStatus),
    Folder(PathBuf, catalog::ProjectStatus),
    Activity,
    Recent(RecentRow),
}

impl HomeRow {
    fn key(&self) -> HomeKey {
        match self {
            Self::Section(label, _) => HomeKey::Section(label),
            Self::Project(project, _) => HomeKey::Project(project.id.clone()),
            Self::Folder(path, _) => HomeKey::Folder(path.clone()),
            Self::Activity => HomeKey::Section("ACTIVITY"),
            Self::Recent(row) => row.key(),
        }
    }
}

impl ProjectsUi {
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(super) fn scroll_fixture_history(
        &mut self,
        history: Vec<(Scope, SessionView)>,
    ) -> gpui::ListState {
        self.replace_history(history);
        self.project_list.list.clone()
    }

    fn replace_history(&mut self, rows: Vec<(Scope, SessionView)>) {
        self.saved_lineage.clear();
        for (scope, row) in &rows {
            let (role, origin) = session_tree::classify_session(row);
            if role.is_subordinate() || origin.is_some() {
                let parent = session_tree::parent_lookup(
                    scope,
                    origin.as_ref(),
                    session_tree::session_parent_id(row),
                );
                let entries = self.saved_lineage.entry(scope.clone()).or_default();
                let handoff = role == Role::Lead;
                if entries.get(&row.id).is_none_or(|(old, link)| {
                    defined::lineage_priority(role, parent.as_ref(), handoff)
                        > defined::lineage_priority(*old, link.as_ref(), *old == Role::Lead)
                }) {
                    entries.insert(row.id.clone(), (role, parent));
                }
            }
        }
        self.history = rows;
        self.invalidate_lists();
    }

    pub(super) fn thread_lineage(
        &self,
        scope: &Scope,
        row: &ox_desk_core::store::ThreadRow,
        origin: Option<&ox_desk_core::origin::Origin>,
    ) -> (Role, Option<ParentLookup>) {
        let role = session_tree::classify_thread(row, origin);
        let parent = session_tree::parent_lookup(scope, origin, row.parent_thread_id.as_deref());
        if let Some((saved, link)) = self
            .saved_lineage
            .get(scope)
            .and_then(|rows| rows.get(&row.id))
            && defined::lineage_priority(*saved, link.as_ref(), *saved == Role::Lead)
                > defined::lineage_priority(
                    role,
                    parent.as_ref(),
                    origin.is_some() && role == Role::Lead,
                )
        {
            (*saved, link.clone())
        } else {
            (role, parent)
        }
    }

    pub(super) fn history(&self) -> &[(Scope, SessionView)] {
        &self.history
    }

    /// This host's threads, live and from history, as Home's Activity lists them.
    pub(super) fn activity(&self) -> &[Recent] {
        &self.activity
    }

    pub(super) fn activity_generation(&self) -> u64 {
        self.activity_generation
    }

    /// When the saved copy on screen was saved, while Home shows one.
    pub(super) fn saved_at(&self) -> Option<i64> {
        self.saved_at
    }

    pub(super) fn home_scroll(&self) -> &gpui::ListState {
        &self.home_list.list
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(super) fn fixture_activity(&self) -> &[Recent] {
        &self.activity
    }

    pub(super) fn invalidate_lists(&mut self) {
        self.activity_revision = None;
        self.home_rows = None;
        self.project_rows = None;
    }

    pub(super) fn reset(&mut self) {
        let epoch = self.history_epoch.wrapping_add(1);
        *self = Self::default();
        self.history_epoch = epoch;
    }

    /// The folder browser keeps its purpose only while the person stays in
    /// the flow that opened it.
    pub(super) fn navigate(&mut self, screen: Screen) {
        if screen != Screen::Projects {
            self.activity_actions = None;
        }
        if !matches!(
            screen,
            Screen::Folders | Screen::NewProject | Screen::Project
        ) {
            self.pick = None;
        }
        if screen != Screen::Project {
            self.rules_picker = None;
        }
        self.pending_hooks = None;
        self.hook_details_expanded = false;
    }
}

fn chip(id: (&'static str, usize), label: impl Into<gpui::SharedString>, on: bool) -> Button {
    button(id, label).selected(on).toggled(on)
}

fn level_label(level: Level) -> &'static str {
    match level {
        Level::Read => "Read",
        Level::Write => "Write",
        Level::Classifier => "Classifier",
        Level::Yolo => "YOLO",
    }
}

fn results_label(results: ProjectResults) -> &'static str {
    match results {
        ProjectResults::Branch => "Branch",
        ProjectResults::Ref => "Ref",
        ProjectResults::Direct => "Directly between hosts",
    }
}

fn label(text: &'static str, palette: Palette) -> gpui::Div {
    div()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(palette.fg))
        .child(text)
}

fn note(text: impl Into<gpui::SharedString>, palette: Palette) -> gpui::Div {
    div()
        .text_sm()
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap_2()
}

impl Mobile {
    pub(super) fn defined(&self) -> &[Project] {
        self.directory.defined.as_deref().unwrap_or_default()
    }

    pub(super) fn find_project(&self, id: &str) -> Option<&Project> {
        self.defined().iter().find(|p| p.id == id)
    }

    /// The defined project whose folder holds `path`, if the host stores projects.
    pub(super) fn defined_owner(&self, path: &std::path::Path) -> Option<&Project> {
        projects::owner(self.defined(), path)
    }

    /// The host's projects were read again: refresh the recent threads too.
    pub(super) fn projects_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.catalog.invalidate_rows();
        self.projects_ui.invalidate_lists();
        let error = self.directory.projects_error.clone();
        self.projects_ui.health.listed(error);
        self.refresh_favorites(window, cx);
        self.watch_home_routines(window, cx);
        let read = self.projects_ui.launch_history.directory_arrived();
        if !self.directory.support.projects {
            // This host keeps no history to wait for.
            self.projects_ui.history_fresh = true;
        } else if read {
            self.load_history(window, cx);
        }
    }

    /// Read the host's session history across every folder for Home Activity.
    pub(crate) fn load_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let ui = &mut self.projects_ui;
        ui.history_epoch = ui.history_epoch.wrapping_add(1);
        let epoch = ui.history_epoch;
        ui.history_state = History::Loading;
        let task = cx.background_spawn(async move { remote::session_history(client) });
        ui.history_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.projects_ui.history_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                match result {
                    Ok(rows) => {
                        app.projects_ui.replace_history(rows);
                        app.catalog.invalidate_rows();
                        app.conversation_worker_count.set(None);
                        app.sessions_signature = None;
                        app.projects_ui.history_state = History::Ready;
                        app.projects_ui.history_fresh = true;
                        app.projects_ui.launch_history.finished(true);
                        app.saved_home_progress(cx);
                    }
                    Err(error) => {
                        app.projects_ui.history_state = History::Failed(error.to_string());
                        app.projects_ui.launch_history.finished(false);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn recent_sessions(&self) -> impl Iterator<Item = Recent> + '_ {
        let history = self
            .projects_ui
            .history
            .iter()
            .filter(|(scope, row)| !self.catalog.archived_id(scope, &row.id))
            .map(|(scope, row)| self.catalog.recent_session(scope, row, false));
        self.catalog.recent().into_iter().chain(history)
    }

    pub(super) fn sync_recent_activity(&mut self) {
        let revision = self.catalog.data_revision();
        if self.projects_ui.activity_revision != Some(revision) {
            self.projects_ui.activity = defined::recent_activity(self.recent_sessions());
            self.projects_ui.activity_revision = Some(revision);
            self.projects_ui.activity_generation =
                self.projects_ui.activity_generation.wrapping_add(1);
        }
    }

    fn recent_rows(&self, project: Option<&str>, query: &str) -> Vec<RecentRow> {
        let ui = &self.projects_ui;
        defined::recent_rows(
            &ui.activity,
            self.defined(),
            project,
            query,
            &ui.fold,
            ui.show_other_workers,
        )
    }

    pub(super) fn toggle_recent_branch(
        &mut self,
        key: (Scope, String),
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        self.projects_ui.fold.toggle(key, expanded);
        self.rebuild_recent_rows(cx);
    }

    fn rebuild_recent_rows(&mut self, cx: &mut Context<Self>) {
        self.projects_ui.home_rows = None;
        self.projects_ui.project_rows = None;
        cx.notify();
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(super) fn fixture_recent_rows(&self) -> Vec<(String, usize)> {
        let session = |row: &RecentRow| match row {
            RecentRow::Thread(node) => Some((node.key.1.clone(), node.depth)),
            _ => None,
        };
        match self.screen {
            Screen::Projects => self
                .shown_home_rows()
                .0
                .iter()
                .filter_map(|row| match row {
                    HomeRow::Recent(row) => session(row),
                    _ => None,
                })
                .collect(),
            Screen::Project => self
                .projects_ui
                .project_rows
                .iter()
                .flat_map(|p| &p.rows)
                .filter_map(session)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Open a project's hub. One-folder and multi-folder projects behave the
    /// same: threads first, with Settings one tap away.
    pub(crate) fn open_defined_project(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.find_project(&id).is_none() {
            return;
        }
        self.interrupt_tap();
        self.open_project_screen(id, window, cx);
    }

    pub(super) fn open_project_screen(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.find_project(&id).cloned() else {
            return;
        };
        self.init_project_forms(&project, window, cx);
        self.projects_ui.project_list.scroll_to_start();
        let worktrees_for = id.clone();
        self.projects_ui.worktrees.clear();
        self.projects_ui.worktrees_for = None;
        self.projects_ui.worktree_error = None;
        self.projects_ui.worktree_action_error = None;
        self.projects_ui.worktree_created = None;
        self.projects_ui.confirming_worktree = None;
        self.projects_ui.open = Some(id);
        self.projects_ui.rules_picker = None;
        self.projects_ui.show_settings = false;
        self.navigate(Screen::Project, window, cx);
        self.load_worktrees(worktrees_for, window, cx);
    }

    /// Read the open project's worktrees. A host without `WORKTREES` lists none.
    fn load_worktrees(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.directory.support.worktrees {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(source) = self
            .find_project(&project)
            .and_then(|p| p.folders.first().cloned())
        else {
            return;
        };
        self.projects_ui.worktrees_for = Some(project.clone());
        self.projects_ui.worktrees_generation =
            self.projects_ui.worktrees_generation.wrapping_add(1);
        let generation = self.projects_ui.worktrees_generation;
        let epoch = self.pairing_epoch;
        let pairing = client.local_pairing_id().to_owned();
        let task = cx.background_spawn(async move { remote::worktrees(client, source) });
        self.projects_ui.worktrees_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.pairing_epoch != epoch
                    || app.projects_ui.worktrees_generation != generation
                    || app.projects_ui.worktrees_for.as_deref() != Some(project.as_str())
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|c| c.local_pairing_id() != pairing)
                {
                    return;
                }
                match result {
                    Ok(worktrees) => {
                        app.projects_ui.worktrees = worktrees;
                        app.projects_ui.worktree_error = None;
                    }
                    Err(error) => app.projects_ui.worktree_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
    }

    fn create_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .projects_ui
            .worktree_name
            .as_ref()
            .map(|field| field.text(cx))
            .unwrap_or_default();
        let name = defined::normalize_worktree_name(&raw);
        let op_id = remote::new_worktree_operation_id();
        self.create_worktree_with_hooks(name, op_id, Vec::new(), false, window, cx);
    }

    fn create_worktree_with_hooks(
        &mut self,
        name: Option<String>,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let Some(project) = self.projects_ui.open.clone() else {
            return;
        };
        let Some(source) = self
            .find_project(&project)
            .and_then(|p| p.folders.first().cloned())
        else {
            return;
        };
        self.projects_ui.confirming_worktree = None;
        self.projects_ui.pending_hooks = None;
        self.projects_ui.hook_details_expanded = false;
        self.projects_ui.worktree_action_error = None;
        self.projects_ui.worktree_created = None;
        self.busy = true;
        window.blur(cx);
        let retry_name = name.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            remote::new_worktree_with_hooks(
                client,
                source,
                name,
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(remote::WorktreeCreateOutcome::Created(path)) => {
                        app.projects_ui.worktree_created = Some(path);
                        if let Some(field) = app.projects_ui.worktree_name.as_ref() {
                            field.set(String::new(), window, cx);
                        }
                    }
                    Ok(remote::WorktreeCreateOutcome::ApprovalRequired(hooks)) => {
                        app.projects_ui.hook_details_expanded = false;
                        app.projects_ui.pending_hooks = Some(PendingMobileHooks::CreateWorktree {
                            name: retry_name,
                            operation_id: retry_op,
                            hooks,
                        });
                    }
                    Err(error) => app.projects_ui.worktree_action_error = Some(error.to_string()),
                }
                app.load_worktrees(project.clone(), window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn remove_worktree(
        &mut self,
        path: PathBuf,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op_id = remote::new_worktree_operation_id();
        self.remove_worktree_with_hooks(path, force, op_id, Vec::new(), false, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn remove_worktree_with_hooks(
        &mut self,
        path: PathBuf,
        force: bool,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let Some(project) = self.projects_ui.open.clone() else {
            return;
        };
        let Some(source) = self
            .find_project(&project)
            .and_then(|p| p.folders.first().cloned())
        else {
            return;
        };
        self.projects_ui.confirming_worktree = None;
        self.projects_ui.pending_hooks = None;
        self.projects_ui.hook_details_expanded = false;
        self.projects_ui.worktree_action_error = None;
        self.projects_ui.worktree_created = None;
        self.busy = true;
        let retry_path = path.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            remote::remove_worktree_with_hooks(
                client,
                source,
                path,
                force,
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(remote::WorktreeRemoveOutcome::Removed) => {}
                    Ok(remote::WorktreeRemoveOutcome::ApprovalRequired(hooks)) => {
                        app.projects_ui.hook_details_expanded = false;
                        app.projects_ui.pending_hooks = Some(PendingMobileHooks::RemoveWorktree {
                            path: retry_path,
                            force,
                            operation_id: retry_op,
                            hooks,
                        });
                    }
                    Err(error) => app.projects_ui.worktree_action_error = Some(error.to_string()),
                }
                app.load_worktrees(project.clone(), window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn run_mobile_project_action(
        &mut self,
        project_folder: PathBuf,
        action_name: String,
        action_label: String,
        approved_sha256: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.projects_ui.pending_hooks = None;
        self.projects_ui.action_notice = None;
        self.busy = true;
        let retry_folder = project_folder.clone();
        let retry_name = action_name.clone();
        let retry_label = action_label.clone();
        let task = cx.background_spawn(async move {
            remote::run_project_action(
                client,
                project_folder.clone(),
                Some(project_folder),
                action_name,
                false,
                approved_sha256,
            )
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.busy = false;
                match result {
                    Ok(ox_desk_core::host_protocol::ProjectActionOutcome::Completed {
                        exit_code,
                        output,
                        host,
                        duration_ms,
                    }) => {
                        let where_str = host
                            .as_deref()
                            .map(|h| format!(" on {h}"))
                            .unwrap_or_default();
                        let snippet = output
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| format!(": {s}"))
                            .unwrap_or_default();
                        if exit_code == Some(0) {
                            app.projects_ui.action_notice = Some((
                                Tone::Success,
                                format!(
                                    "{retry_label}{where_str} finished in {duration_ms}ms{snippet}"
                                ),
                            ));
                        } else {
                            let code = exit_code.map_or("signal".into(), |c| c.to_string());
                            app.projects_ui.action_notice = Some((
                                Tone::Error,
                                format!("{retry_label}{where_str} exited ({code}){snippet}"),
                            ));
                        }
                    }
                    Ok(ox_desk_core::host_protocol::ProjectActionOutcome::ApprovalRequired {
                        prompt,
                    }) => {
                        app.projects_ui.hook_details_expanded = false;
                        app.projects_ui.pending_hooks = Some(PendingMobileHooks::ProjectAction {
                            project_folder: retry_folder,
                            action_name: retry_name,
                            action_label: retry_label,
                            prompt,
                        });
                    }
                    Err(err) => {
                        app.projects_ui.action_notice =
                            Some((Tone::Error, format!("{retry_label} failed: {err}")));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn hook_approval_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let pending = self.projects_ui.pending_hooks.clone()?;
        let palette = Palette::get(cx);
        let busy = self.busy;
        let expanded = self.projects_ui.hook_details_expanded;
        let prompts: Vec<ox_desk_core::host_protocol::HookApprovalPrompt> = match &pending {
            PendingMobileHooks::CreateWorktree { hooks, .. }
            | PendingMobileHooks::RemoveWorktree { hooks, .. }
            | PendingMobileHooks::StartWorktreeThread { hooks, .. } => hooks.clone(),
            PendingMobileHooks::ProjectAction { prompt, .. } => vec![prompt.clone()],
        };
        let is_worktree_op = !matches!(pending, PendingMobileHooks::ProjectAction { .. });
        let approve_label = match &pending {
            PendingMobileHooks::StartWorktreeThread { .. } => "Approve SHA-256 & start",
            _ => "Approve SHA-256 & run",
        };
        let sha256s: Vec<String> = prompts.iter().map(|p| p.sha256.clone()).collect();
        let for_approve = pending.clone();
        let for_skip = pending;

        let mut sheet = arcade::card(palette)
            .border_color(rgb(palette.warning))
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(
                        palette,
                        Tone::Warning,
                        "REPOSITORY HOOK APPROVAL",
                        cx,
                    ))
                    .child(
                        button("hook-approval-close", "Close")
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.projects_ui.pending_hooks = None;
                                app.projects_ui.hook_details_expanded = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(note(
                "Approve the exact SHA-256 script content before running on this host.",
                palette,
            ))
            .child(
                row().child(
                    button(
                        "hook-approval-toggle-details",
                        if expanded {
                            "Compact view"
                        } else {
                            "Show full command & SHA-256"
                        },
                    )
                    .min_h(px(arcade::TOUCH_TARGET))
                    .ghost()
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.projects_ui.hook_details_expanded =
                            !app.projects_ui.hook_details_expanded;
                        cx.notify();
                    })),
                ),
            );

        for pr in &prompts {
            let cmd_line = div()
                .min_w_0()
                .text_color(rgb(palette.fg))
                .when(expanded, |d| d.whitespace_normal())
                .when(!expanded, |d| d.truncate())
                .child(format!("{} · {}", pr.label, pr.command_display));
            let sha_line = div()
                .min_w_0()
                .text_color(rgb(palette.muted))
                .when(expanded, |d| d.whitespace_normal())
                .when(!expanded, |d| d.truncate())
                .child(format!("SHA-256: {}", pr.sha256));
            let mut well = arcade::mono_well(palette, cx)
                .child(cmd_line)
                .child(sha_line);
            if let Some(excerpt) = &pr.script_excerpt {
                well = well.child(
                    div()
                        .pt_1()
                        .whitespace_normal()
                        .text_color(rgb(palette.muted))
                        .child(excerpt.clone()),
                );
            }
            sheet = sheet.child(well);
        }

        let mut footer = row().flex_wrap().gap_2().child(
            arcade::primary_keycap(
                button("hook-approval-approve", approve_label)
                    .min_h(px(48.))
                    .disabled(busy),
                palette,
            )
            .on_click(cx.listener(move |app, _, window, cx| match &for_approve {
                PendingMobileHooks::CreateWorktree {
                    name, operation_id, ..
                } => {
                    app.create_worktree_with_hooks(
                        name.clone(),
                        operation_id.clone(),
                        sha256s.clone(),
                        false,
                        window,
                        cx,
                    );
                }
                PendingMobileHooks::RemoveWorktree {
                    path,
                    force,
                    operation_id,
                    ..
                } => {
                    app.remove_worktree_with_hooks(
                        path.clone(),
                        *force,
                        operation_id.clone(),
                        sha256s.clone(),
                        false,
                        window,
                        cx,
                    );
                }
                PendingMobileHooks::StartWorktreeThread {
                    source,
                    chosen,
                    report,
                    operation_id,
                    ..
                } => {
                    app.start_worktree_thread_with_hooks(
                        source.clone(),
                        chosen.clone(),
                        report.clone(),
                        operation_id.clone(),
                        sha256s.clone(),
                        false,
                        window,
                        cx,
                    );
                }
                PendingMobileHooks::ProjectAction {
                    project_folder,
                    action_name,
                    action_label,
                    prompt,
                } => {
                    app.run_mobile_project_action(
                        project_folder.clone(),
                        action_name.clone(),
                        action_label.clone(),
                        Some(prompt.sha256.clone()),
                        window,
                        cx,
                    );
                }
            })),
        );
        if is_worktree_op {
            footer = footer.child(
                button("hook-approval-skip", "Skip hooks")
                    .min_h(px(48.))
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| match &for_skip {
                        PendingMobileHooks::CreateWorktree {
                            name, operation_id, ..
                        } => {
                            app.create_worktree_with_hooks(
                                name.clone(),
                                operation_id.clone(),
                                Vec::new(),
                                true,
                                window,
                                cx,
                            );
                        }
                        PendingMobileHooks::RemoveWorktree {
                            path,
                            force,
                            operation_id,
                            ..
                        } => {
                            app.remove_worktree_with_hooks(
                                path.clone(),
                                *force,
                                operation_id.clone(),
                                Vec::new(),
                                true,
                                window,
                                cx,
                            );
                        }
                        PendingMobileHooks::StartWorktreeThread {
                            source,
                            chosen,
                            report,
                            operation_id,
                            ..
                        } => {
                            app.start_worktree_thread_with_hooks(
                                source.clone(),
                                chosen.clone(),
                                report.clone(),
                                operation_id.clone(),
                                Vec::new(),
                                true,
                                window,
                                cx,
                            );
                        }
                        PendingMobileHooks::ProjectAction { .. } => {}
                    })),
            );
        }
        footer = footer.child(
            button("hook-approval-cancel", "Cancel")
                .min_h(px(48.))
                .disabled(busy)
                .on_click(cx.listener(|app, _, _, cx| {
                    app.projects_ui.pending_hooks = None;
                    app.projects_ui.hook_details_expanded = false;
                    cx.notify();
                })),
        );

        Some(sheet.child(footer).into_any_element())
    }

    /// The open project's worktrees, each with what it holds and a way to remove it.
    fn worktrees_section(&self, project: &Project, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.directory.support.worktrees {
            return None;
        }
        let palette = Palette::get(cx);
        let linked: Vec<_> = self
            .projects_ui
            .worktrees
            .iter()
            .filter(|w| !w.main)
            .cloned()
            .collect();
        let busy = self.busy;
        let has_source = !project.folders.is_empty();
        let mut card =
            arcade::card(palette).child(arcade::eyebrow(palette, Tone::Muted, "WORKTREES", cx));
        if let Some(field) = self.projects_ui.worktree_name.as_ref() {
            card = card.child(field.view(cx)).child(
                button("worktree-create", "New worktree")
                    .w_full()
                    .disabled(busy || !has_source)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.create_worktree(window, cx);
                    })),
            );
        }
        if let Some(error) = &self.projects_ui.worktree_action_error {
            card = card.child(note(error.clone(), palette));
        }
        if let Some(error) = &self.projects_ui.worktree_error {
            card = card.child(note(error.clone(), palette));
        }
        if let Some(path) = self.projects_ui.worktree_created.clone() {
            card = card
                .child(arcade::banner(
                    palette,
                    Tone::Success,
                    "CREATED",
                    format!("{} is ready.", projects::folder_name(&path)),
                    cx,
                ))
                .child(
                    button("worktree-created-thread", "New thread in it")
                        .w_full()
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.start_thread_in_folder(path.clone(), window, cx);
                        })),
                );
        }
        let confirm_setting = crate::preferences::load_confirm_worktree_removal().confirms();
        for worktree in linked {
            let name = worktree
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| worktree.path.display().to_string());
            let branch = worktree.branch.clone().unwrap_or_else(|| "detached".into());
            let state = if worktree.submodules {
                "submodules".to_owned()
            } else if worktree.unverified > 0 {
                format!("{} hidden by Git", worktree.unverified)
            } else {
                match (worktree.dirty, worktree.ignored) {
                    (0, 0) => "clean".to_owned(),
                    (dirty, 0) => format!("{dirty} uncommitted"),
                    (0, ignored) => format!("{ignored} ignored files"),
                    (dirty, ignored) => format!("{dirty} uncommitted, {ignored} ignored"),
                }
            };
            let needs_confirmation = worktree.dirty > 0
                || worktree.ignored > 0
                || worktree.unverified > 0
                || worktree.submodules
                || !worktree.ox;
            let confirming =
                self.projects_ui.confirming_worktree.as_deref() == Some(worktree.path.as_path());
            let path = worktree.path.clone();
            let for_remove = path.clone();
            let for_force = path.clone();
            let for_thread = path.clone();
            let row = row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("{name} · {branch} · {state}")),
                )
                .when_some(worktree.branch.clone(), |row, branch| {
                    let key = code_copy::scoped_key(
                        "",
                        "",
                        "",
                        &worktree.path.to_string_lossy(),
                        None,
                        &branch,
                    );
                    row.child(
                        code_copy::quiet_copy(
                            gpui::SharedString::from(format!("worktree-copy-{name}")),
                            palette,
                            &key,
                            "Copy branch",
                            "branch name",
                        )
                        .on_click(move |_, _, cx| {
                            code_copy::copy_text(key.clone(), &branch, cx);
                        }),
                    )
                })
                .when(!confirming && !busy, |row| {
                    row.child(
                        button(
                            gpui::SharedString::from(format!("worktree-thread-{name}")),
                            "New thread",
                        )
                        .accessibility_label(format!("New thread in {name}"))
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.start_thread_in_folder(for_thread.clone(), window, cx);
                            },
                        )),
                    )
                    .child(
                        button(
                            gpui::SharedString::from(format!("worktree-remove-{name}")),
                            "Remove",
                        )
                        .disabled(busy)
                        .accessibility_label("Remove this worktree")
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if needs_confirmation && confirm_setting {
                                    app.projects_ui.confirming_worktree = Some(for_remove.clone());
                                    cx.notify();
                                } else {
                                    app.remove_worktree(
                                        for_remove.clone(),
                                        needs_confirmation,
                                        window,
                                        cx,
                                    );
                                }
                            },
                        )),
                    )
                })
                .when(confirming, |row| {
                    row.child(
                        button(
                            gpui::SharedString::from(format!("worktree-force-{name}")),
                            "Remove anyway",
                        )
                        .danger()
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.remove_worktree(for_force.clone(), true, window, cx);
                            },
                        )),
                    )
                    .child(
                        button(
                            gpui::SharedString::from(format!("worktree-keep-{name}")),
                            "Keep",
                        )
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.projects_ui.confirming_worktree = None;
                            cx.notify();
                        })),
                    )
                });
            card = card.child(row);
        }
        card = card.child(note(
            "The branch stays, so commits remain. Uncommitted and ignored files need Remove anyway.",
            palette,
        ));
        Some(card)
    }

    fn init_project_forms(
        &mut self,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = DetailForm {
            project: project.id.clone(),
            opened_name: project.name.clone(),
            opened_repository: project.repository.clone(),
            name: Field::new("Project name", &project.name, window, cx),
            repository: Field::new(
                "owner/repo or repository URL",
                project.repository.as_deref().unwrap_or_default(),
                window,
                cx,
            ),
        };
        self.projects_ui.detail = Some(detail);
        self.projects_ui.rules = Some(Self::rules_form(project, window, cx));
        self.projects_ui.worktree_name = Some(Field::new(
            "Optional name (creates ox/<name>)",
            "",
            window,
            cx,
        ));
    }

    fn rules_form(project: &Project, window: &mut Window, cx: &mut Context<Self>) -> RulesForm {
        let draft = RulesDraft::from_workers(project.workers.as_ref());
        let named = draft
            .named
            .iter()
            .map(|(name, host)| {
                (
                    Field::new("Rule name", name, window, cx),
                    Field::new("Host or label:NAME", host, window, cx),
                )
            })
            .collect();
        RulesForm {
            project: project.id.clone(),
            placement_default: Field::new(
                "Not set · host name or label:NAME",
                &draft.placement_default,
                window,
                cx,
            ),
            placement_os: Field::new("Not set · linux or macos", &draft.placement_os, window, cx),
            background_placement: Field::new(
                "Named rule or off",
                &draft.background_placement,
                window,
                cx,
            ),
            result_days: Field::new("Not set · days", &draft.result_max_age_days, window, cx),
            max_minutes: Field::new(
                "Not set · 1 to 10080",
                &draft.default_max_minutes,
                window,
                cx,
            ),
            max_per_parent: Field::new("Off · workers at once", &draft.max_per_parent, window, cx),
            named,
            opened: draft.clone(),
            draft,
        }
    }

    /// Show what the host saved in the one form that sent it.
    fn show_saved(
        &mut self,
        saved: Saved,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = self
            .projects_ui
            .detail
            .as_mut()
            .filter(|detail| detail.project == project.id);
        match (saved, detail) {
            (Saved::Name, Some(detail)) => {
                detail.opened_name.clone_from(&project.name);
                detail.name.set(project.name.clone(), window, cx);
            }
            (Saved::Repository, Some(detail)) => {
                detail.opened_repository.clone_from(&project.repository);
                detail
                    .repository
                    .set(project.repository.clone().unwrap_or_default(), window, cx);
            }
            (Saved::WorkerRules, _) => {
                self.projects_ui.rules = Some(Self::rules_form(project, window, cx));
            }
            (Saved::Choice, _) | (_, None) => {}
        }
    }

    fn open_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_ui.new_form.is_none() {
            self.projects_ui.new_form = Some(NewForm {
                name: Field::new("Project name", "", window, cx),
                repository: Field::new("Optional · owner/repo or URL", "", window, cx),
                folders: Vec::new(),
            });
        }
        self.navigate(Screen::NewProject, window, cx);
    }

    /// Where Back leaves the folder browser.
    pub(super) fn folders_back(&self) -> Screen {
        match self.projects_ui.pick {
            Some(Pick::NewProject) => Screen::NewProject,
            Some(Pick::Project(_)) => Screen::Project,
            None if self.directory.support.projects => Screen::NewProject,
            None => Screen::Projects,
        }
    }

    fn pick_folder(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        self.projects_ui.pick = Some(pick);
        self.open_browse(window, cx);
    }

    /// Send one edit. Its reply replaces the phone's copy of the host's projects.
    fn send_edit(
        &mut self,
        edit: Result<ProjectEdit, String>,
        after: After,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edit = match edit {
            Ok(edit) => edit,
            Err(message) => return self.failure(io::Error::other(message), cx),
        };
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        self.busy = true;
        self.error = None;
        self.notice = None;
        let revision = self.directory.projects_revision;
        let task = cx.background_spawn(async move { remote::edit_project(client, edit, revision) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                match result {
                    Ok(reply) => {
                        // A reply older than a listing already read changes nothing.
                        if defined::is_current(app.directory.projects_revision, reply.revision) {
                            app.directory.defined = Some(reply.projects);
                            app.catalog.invalidate_rows();
                            app.projects_ui.invalidate_lists();
                            app.directory.projects_revision =
                                reply.revision.or(app.directory.projects_revision);
                            // Every reply from such a host carries the default as saved.
                            if app.directory.support.new_thread_route {
                                app.directory.new_thread_route = reply.new_thread_route;
                            }
                        }
                        if matches!(after, After::Repaired) {
                            app.projects_ui.health.repaired(reply.notes);
                            app.refresh_projects(window, cx);
                        } else {
                            app.edit_saved(reply.project, after, window, cx);
                        }
                    }
                    Err(error) => {
                        // The host refused, most often because the projects changed
                        // since this phone read them. Read them again; the forms keep
                        // what was typed so the edit can be sent again.
                        app.refresh_projects(window, cx);
                        app.failure(error, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn edit_saved(
        &mut self,
        changed: Option<String>,
        after: After,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match after {
            After::Stay(saved) => {
                let open = self
                    .projects_ui
                    .open
                    .clone()
                    .and_then(|id| self.find_project(&id).cloned());
                match open {
                    Some(project) if self.screen == Screen::Project => {
                        self.show_saved(saved, &project, window, cx)
                    }
                    Some(_) => {}
                    None => self.navigate(Screen::Projects, window, cx),
                }
            }
            After::Home(notice) => {
                self.navigate(Screen::Projects, window, cx);
                self.notice = Some(notice);
            }
            After::Repaired => {}
            After::Created => {
                self.projects_ui.new_form = None;
                match changed {
                    Some(id) => self.open_project_screen(id, window, cx),
                    None => self.navigate(Screen::Projects, window, cx),
                }
            }
        }
    }

    /// The route "New thread" starts on: the host's default for new threads,
    /// else the last one this phone used, else the newest live session's, while
    /// the host still offers it (`new_thread_route::choose`).
    pub(super) fn new_thread_route(&self) -> Start {
        let newest = || {
            self.catalog
                .recent()
                .into_iter()
                .max_by_key(|row| row.updated_at)
                .map(|row| row.scope.route)
        };
        new_thread::choose(
            self.directory.support.new_thread_route,
            self.directory.new_thread_route.as_ref(),
            self.last_route.clone().or_else(newest),
            &self.directory.routes,
        )
    }

    /// Save, or with `None` clear, the host's default route for new threads.
    /// It travels like every project edit, at the revision last seen, but does
    /// not hold the screen busy: a route picked with "Use as default" opens its
    /// conversation at the same time.
    pub(super) fn set_new_thread_default(
        &mut self,
        route: Option<Route>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let notice = match &route {
            Some(route) => format!("New threads start on {}.", new_thread::title(route)),
            None => "No default: a new thread uses the route you used last, or asks.".to_owned(),
        };
        let edit = new_thread::set_default(route);
        let revision = self.directory.projects_revision;
        let task = cx.background_spawn(async move { remote::edit_project(client, edit, revision) });
        self.projects_ui.default_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                match result {
                    Ok(reply) => {
                        if defined::is_current(app.directory.projects_revision, reply.revision) {
                            app.directory.defined = Some(reply.projects);
                            app.directory.projects_revision =
                                reply.revision.or(app.directory.projects_revision);
                            if app.directory.support.new_thread_route {
                                app.directory.new_thread_route = reply.new_thread_route;
                            }
                            app.projects_ui.invalidate_lists();
                        }
                        app.notice = Some(notice);
                    }
                    Err(error) => {
                        app.refresh_projects(window, cx);
                        app.failure(error, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Open a new conversation on `route` in the folder the Routes screen shows,
    /// for "New thread" or a draft moving to another route. The folder is the
    /// same one, so a scratch thread never gets a second folder.
    pub(super) fn open_new_thread_on(
        &mut self,
        route: Route,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.clone() else {
            return;
        };
        // "New thread with…" started from a project follows the same policy as "+".
        // "New thread with…" follows the project's policy too, but a checkout this
        // flow already made is not replaced by a second one.
        let already_isolated = project
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == ".worktrees");
        if self.route_pick == RoutePick::NewThread
            && self.directory.support.worktrees
            && !already_isolated
            && self.defined_owner(&project).is_some_and(|owner| {
                owner.new_session == Some(ox_desk_core::host_protocol::SessionStart::Worktree)
            })
        {
            let report = self.error_report_route.take();
            self.start_worktree_thread(project, Some(route), report, window, cx);
            return;
        }
        if let Some(report) = self.error_report_route.take() {
            self.open_error_report(project, route, report, window, cx);
            return;
        }
        self.interrupt_tap();
        if self.route_pick == RoutePick::Draft {
            // What was typed moves with the draft to the new route.
            self.carry_draft = self
                .scope
                .clone()
                .zip(self.store().map(|store| store.draft(None).to_owned()))
                .map(|(from, text)| new_thread::DraftMove { from, text });
        }
        self.start_thread_in = Some(project.clone());
        let scope = Scope { project, route };
        if self.scope.as_ref() == Some(&scope)
            && self.store().is_some_and(|store| {
                !matches!(store.state(), ox_desk_core::store::Connection::Closed(_))
            })
        {
            self.start_thread_in = None;
            self.carry_draft = None;
            self.begin_new_draft();
            self.navigate(Screen::Conversation, window, cx);
            self.refresh_conversation(window, cx);
        } else {
            self.connect_scope(scope, window, cx);
        }
    }

    /// Ask the host for a fresh scratch folder and open a new conversation in it.
    /// Without a usable default or remembered route, or when `choose` is set,
    /// the Routes screen asks.
    pub(super) fn start_new_thread(
        &mut self,
        choose: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_scratch_thread(choose, None, window, cx);
    }

    pub(crate) fn send_error_report(
        &mut self,
        report: ox_desk_core::error_report::ErrorReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.client.is_none() {
            return;
        }
        if let Some(project) = report.project().map(PathBuf::from) {
            self.choose_error_report_route(project, report, window, cx);
        } else {
            self.start_scratch_thread(false, Some(report), window, cx);
        }
    }

    fn open_error_report(
        &mut self,
        project: PathBuf,
        route: Route,
        report: ox_desk_core::error_report::ErrorReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interrupt_tap();
        self.connect(
            Scope { project, route },
            SessionOpen::ErrorReport(report),
            window,
            cx,
        );
    }

    fn choose_error_report_route(
        &mut self,
        project: PathBuf,
        report: ox_desk_core::error_report::ErrorReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.new_thread_route() {
            Start::Open(route, _) => self.open_error_report(project, route, report, window, cx),
            Start::Ask { .. } => {
                self.project = Some(project);
                self.error_report_route = Some(report);
                self.route_pick = RoutePick::NewThread;
                self.navigate(Screen::Routes, window, cx);
            }
        }
    }

    fn start_scratch_thread(
        &mut self,
        choose: bool,
        report: Option<ox_desk_core::error_report::ErrorReport>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        self.interrupt_tap();
        self.busy = true;
        self.error = None;
        self.notice = None;
        let from = self.screen;
        let task = cx.background_spawn(async move { remote::new_scratch(client) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                if app.screen != from
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(path) => {
                        if let Some(report) = report {
                            app.choose_error_report_route(path, report, window, cx);
                            return;
                        }
                        app.start_thread_in = Some(path.clone());
                        match app.new_thread_route() {
                            Start::Open(route, _) if !choose => app.connect_scope(
                                Scope {
                                    project: path,
                                    route,
                                },
                                window,
                                cx,
                            ),
                            _ => {
                                app.project = Some(path);
                                app.route_pick = RoutePick::NewThread;
                                app.navigate(Screen::Routes, window, cx);
                            }
                        }
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The Folders screen's actions for the folder it shows.
    pub(super) fn folder_actions(&self, here: PathBuf, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let busy = self.busy;
        match self.projects_ui.pick.clone() {
            Some(Pick::NewProject) => row().child(
                arcade::primary_keycap(button("add-picked-folder", "Add this folder"), palette)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.add_new_project_folder(here.clone(), window, cx);
                    })),
            ),
            Some(Pick::Project(id)) => {
                let (name, present) = self.find_project(&id).map_or_else(Default::default, |p| {
                    (p.name.clone(), p.folders.contains(&here))
                });
                let caption = if present {
                    format!("Already in {name}")
                } else {
                    format!("Add this folder to {name}")
                };
                row().child(
                    arcade::primary_keycap(button("add-picked-folder", caption), palette)
                        .disabled(busy || present)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            let edit = app
                                .find_project(&id)
                                .ok_or_else(|| "That project is no longer on the host.".to_owned())
                                .and_then(|p| defined::add_folder(p, &here));
                            let refused = edit.is_err();
                            app.send_edit(edit, After::Stay(Saved::Choice), window, cx);
                            // Back to the settings that asked for the folder, with
                            // everything typed there. A refusal stays here, where
                            // another folder can be picked.
                            if !refused && app.screen == Screen::Folders {
                                app.projects_ui.show_settings = true;
                                app.navigate(Screen::Project, window, cx);
                            }
                        })),
                )
            }
            None => {
                let open = here.clone();
                row()
                    .child(
                        arcade::primary_keycap(
                            button("choose-folder", "Choose this folder"),
                            palette,
                        )
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.project = Some(open.clone());
                                app.navigate(Screen::Routes, window, cx);
                            },
                        )),
                    )
                    .when(self.directory.support.projects, |row| {
                        row.child(
                            button("folder-make-project", "Make project here")
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.send_edit(
                                        Ok(defined::create_from_folder(&here)),
                                        After::Created,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
            }
        }
    }

    fn add_new_project_folder(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.projects_ui.new_form.as_mut() else {
            return;
        };
        if !form.folders.contains(&folder) {
            form.folders.push(folder.clone());
        }
        if form.name.text(cx).trim().is_empty() {
            form.name.set(projects::folder_name(&folder), window, cx);
        }
        self.navigate(Screen::NewProject, window, cx);
    }

    /// Home's overflow lives in the scrolling header so large type and the
    /// keyboard never leave actions unreachable. The title bar owns Close.
    pub(super) fn home_tools(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::Div> {
        let recovery = !self.has_host_tab();
        if !recovery && !self.overview.more_open {
            return None;
        }
        let scale = (cx.theme().font_size.as_f32() / 16.).max(1.);
        let action = |id: &'static str, label: &'static str| {
            button(id, label)
                .flex_1()
                .min_w(px(100. * scale))
                .disabled(self.busy)
        };
        let refreshing = self.is_projects_refreshing();
        Some(
            row()
                .when(recovery, |bar| {
                    bar.child(
                        action("paired-hosts", "Hosts")
                            .disabled(!self.can_open_hosts())
                            .on_click(window.listener_for(entity, |app, _, window, cx| {
                                app.open_hosts(window, cx)
                            })),
                    )
                })
                .when(self.directory.routines, |bar| {
                    bar.child(
                        action("home-routines", "Routines").on_click(window.listener_for(
                            entity,
                            |app, _, window, cx| {
                                app.overview.more_open = false;
                                app.open_routines(None, window, cx)
                            },
                        )),
                    )
                })
                .child(
                    action(
                        "refresh-projects",
                        if refreshing { "Loading…" } else { "Refresh" },
                    )
                    .disabled(self.busy || refreshing)
                    .on_click(window.listener_for(
                        entity,
                        |app, _, window, cx| {
                            app.overview.more_open = false;
                            app.refresh_all_hosts(window, cx)
                        },
                    )),
                )
                .when(self.client.is_some(), |bar| {
                    bar.child(
                        action("paste-session-link", "Paste link")
                            .accessibility_label("Open a session link from the clipboard")
                            .on_click(window.listener_for(entity, |app, _, window, cx| {
                                app.overview.more_open = false;
                                app.paste_session_link(window, cx)
                            })),
                    )
                }),
        )
    }

    fn project_card(
        &self,
        project: &Project,
        status: catalog::ProjectStatus,
        entity: &gpui::Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let open = project.id.clone();
        let active_bg = arcade::pressed_card_bg(palette);
        let card = arcade::card(palette)
            .flex_1()
            .min_w_0()
            .id((
                gpui::ElementId::from("project"),
                gpui::SharedString::from(open.clone()),
            ))
            .min_h(px(58.))
            .py(px(10.))
            .px(px(12.))
            .gap(px(4.))
            .border_color(rgb(catalog::status_border(palette, status)))
            .active(move |style| style.bg(rgb(active_bg)).border_color(rgb(palette.accent)))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_defined_project(open.clone(), window, cx);
            }))
            .child(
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
                            .child(project.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(catalog::status_badge(status), |row, (tone, text)| {
                                row.child(arcade::status_pill(palette, tone, text, cx))
                            })
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("›"),
                            ),
                    ),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(defined::subtitle(project)),
            );
        let id = project.id.clone();
        div()
            .flex()
            .w_full()
            .items_center()
            .gap_1()
            .child(card)
            .when(!project.folders.is_empty(), |d| {
                d.child(
                    button(format!("home-new-thread:{id}"), "+")
                        .ghost()
                        .w(px(arcade::TOUCH_TARGET))
                        .disabled(self.busy)
                        .accessibility_label(format!("New thread in {}", project.name))
                        .on_click(window.listener_for(entity, move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.interrupt_tap();
                            app.start_project_thread(&id, window, cx);
                        })),
                )
            })
    }

    /// Home on a host that stores projects.
    pub(super) fn home_screen(&mut self, window: &Window, cx: &Context<Self>) -> gpui::AnyElement {
        let all = self.all_hosts_selected();
        let list = if self.mission_control_enabled() && self.catalog.query.trim().is_empty() {
            self.sync_recent_activity();
            self.mission_control_screen(&cx.entity(), window, cx)
        } else if all {
            self.all_hosts_list(cx).into_any_element()
        } else {
            self.current_host_list(cx).into_any_element()
        };
        column()
            .min_h_0()
            .flex_1()
            .child(list)
            .children(self.creation_bar(&cx.entity(), window, cx))
            .into_any_element()
    }

    fn current_host_list(&mut self, cx: &Context<Self>) -> gpui::List {
        self.sync_recent_activity();
        let revision = self.catalog.data_revision();
        let query = &self.catalog.query;
        let cached = self.projects_ui.home_rows.as_ref();
        let changed_query = cached.is_some_and(|rows| rows.query != *query);
        if changed_query {
            self.projects_ui.shown = 0;
            self.projects_ui.home_list.scroll_to_start();
        }
        if changed_query || cached.is_none_or(|current| current.revision != revision) {
            let needle = query.trim();
            let rows = if self.directory.support.projects {
                let projects = self.defined();
                let sections = defined::sections(projects);
                let statuses = self.catalog.scope_statuses();
                let mut rows = Vec::new();
                for (label, mut section) in
                    [("PINNED", sections.pinned), ("PROJECTS", sections.others)]
                {
                    if !needle.is_empty() {
                        section.retain(|project| defined::project_matches(needle, project));
                    }
                    if !section.is_empty() {
                        rows.push(HomeRow::Section(label, Some(section.len())));
                        rows.extend(section.into_iter().map(|project| {
                            HomeRow::Project(
                                project.clone(),
                                defined::status(projects, &project.id, statuses.iter().copied()),
                            )
                        }));
                    }
                }
                rows
            } else {
                let mut statuses = std::collections::HashMap::new();
                for (folder, status) in self.catalog.scope_statuses() {
                    statuses
                        .entry(folder)
                        .and_modify(|old: &mut catalog::ProjectStatus| {
                            *old = (*old).max(status);
                        })
                        .or_insert(status);
                }
                self.directory
                    .projects
                    .iter()
                    .filter(|path| {
                        needle.is_empty()
                            || crate::catalog_rows::activity_matches(
                                needle,
                                [path.to_string_lossy()],
                            )
                    })
                    .map(|path| {
                        HomeRow::Folder(
                            path.clone(),
                            statuses
                                .get(path.as_path())
                                .copied()
                                .unwrap_or(catalog::ProjectStatus::Idle),
                        )
                    })
                    .collect()
            };
            let mut rows = rows;
            rows.push(HomeRow::Activity);
            let mut family_starts = Vec::new();
            let recent = self.recent_rows(None, needle);
            let project_offers = if self.directory.support.projects {
                defined::unowned_folder_rows(&recent, &self.projects_ui.activity, self.defined())
                    .map(|index| rows.len() + index)
                    .collect()
            } else {
                HashSet::new()
            };
            for row in recent {
                if row.starts_family() {
                    family_starts.push(rows.len());
                }
                rows.push(HomeRow::Recent(row));
            }
            self.projects_ui.home_rows = Some(HomeRows {
                revision,
                rows,
                family_starts,
                project_offers,
                query: query.clone(),
            });
            self.sync_home_list();
        }
        let view = cx.weak_entity();
        mobile_list(
            self.projects_ui.home_list.list.clone(),
            move |index, window, cx| {
                let Some(entity) = view.upgrade() else {
                    return div().into_any_element();
                };
                entity.read(cx).home_row(index, &entity, window, cx)
            },
        )
    }

    fn shown_home_rows(&self) -> (&[HomeRow], usize) {
        let Some(home) = &self.projects_ui.home_rows else {
            return (&[], 0);
        };
        let families = home.family_starts.len();
        let shown = defined::recent_shown(families, self.projects_ui.shown);
        let end = home
            .family_starts
            .get(shown)
            .copied()
            .unwrap_or(home.rows.len());
        (&home.rows[..end], families - shown)
    }

    fn sync_home_list(&mut self) {
        let keys = self.shown_home_rows().0.iter().map(HomeRow::key).collect();
        self.projects_ui.home_list.replace(keys);
    }

    fn home_row(
        &self,
        index: usize,
        entity: &gpui::Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let searching = self
            .projects_ui
            .home_rows
            .as_ref()
            .is_some_and(|rows| !rows.query.trim().is_empty());
        if index == 0 {
            let header = column()
                .children(self.home_scene(entity, window, cx))
                .children(self.home_tools(entity, window, cx))
                .child(self.catalog.search_bar(entity, window, cx));
            return if searching {
                header.pb_2().into_any_element()
            } else if self.directory.support.projects {
                header
                    .child(self.home_mission_bar(entity, window, cx))
                    .child(self.home_header(entity, window, cx))
                    .into_any_element()
            } else {
                header
                    .child(self.home_mission_bar(entity, window, cx))
                    .child(self.folder_list_header(entity, window, cx))
                    .into_any_element()
            };
        }
        // Index into the cached rows directly. The list only asks for rows in
        // the shown prefix, plus one footer.
        if let Some(home_row) = self.shown_home_rows().0.get(index - 1) {
            return column()
                .pb_2()
                .child(match home_row {
                    HomeRow::Section(label, count) => {
                        let text = count.map_or_else(
                            || (*label).to_string(),
                            |count| format!("{label} · {count}"),
                        );
                        arcade::section_rule(Palette::get(cx), text, cx).into_any_element()
                    }
                    HomeRow::Project(project, status) => self
                        .project_card(project, *status, entity, window, cx)
                        .into_any_element(),
                    HomeRow::Folder(path, status) => self
                        .project_folder_row(path, *status, entity, window, cx)
                        .into_any_element(),
                    HomeRow::Activity => column()
                        .child(
                            row()
                                .child(div().flex_1().min_w_0().child(arcade::section_rule(
                                    Palette::get(cx),
                                    "ACTIVITY",
                                    cx,
                                )))
                                .child(
                                    button("home-activity", "See all")
                                        .ghost()
                                        .accessibility_label("See all sessions on this host")
                                        .disabled(self.busy || self.client.is_none())
                                        .on_click(
                                            window.listener_for(entity, |app, _, window, cx| {
                                                app.open_catalog(window, cx)
                                            }),
                                        ),
                                ),
                        )
                        .when(!searching, |section| {
                            section
                                .children(self.needs_you_action(entity, window))
                                .children(self.home_routine_activity(entity, window))
                        })
                        .into_any_element(),
                    HomeRow::Recent(row) => {
                        let offers_project = self
                            .projects_ui
                            .home_rows
                            .as_ref()
                            .is_some_and(|home| home.project_offers.contains(&(index - 1)));
                        self.recent_list_row(row, index, None, offers_project, entity, window, cx)
                    }
                })
                .into_any_element();
        }
        self.home_footer(entity, window, cx).into_any_element()
    }

    pub(super) fn scroll_home_to_start(&self) {
        self.projects_ui.home_list.scroll_to_start();
    }

    /// One launch bar in either view. The arrow belongs to New thread and
    /// opens its route picker. The whole split control wraps as one unit.
    fn creation_bar(&self, entity: &Entity<Self>, window: &Window, cx: &App) -> Option<gpui::Div> {
        // Search needs the remaining height while the keyboard is visible.
        #[cfg(target_os = "android")]
        let typing = self.keyboard_px > 0;
        #[cfg(target_os = "ios")]
        let typing = gpui_mobile::keyboard_height() > 0.0;
        let support = &self.directory.support;
        if typing || !(support.scratch || support.projects) {
            return None;
        }
        let palette = Palette::get(cx);
        let host = self.home_host_name();
        let scale = (cx.theme().font_size.as_f32() / 16.).max(1.);
        let destination = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .child(format!("Start on {host}")),
            )
            .when_some(
                self.directory
                    .new_thread_route
                    .as_ref()
                    .filter(|_| support.scratch),
                |line, route| {
                    // Leave the destination legible before spending space on billing details.
                    let route_label = if window.viewport_size().width < px(360. * scale) {
                        new_thread::harness(route.runtime).to_owned()
                    } else {
                        new_thread::title(route)
                    };
                    line.child(
                        note(format!("Default · {route_label}"), palette)
                            .text_xs()
                            .min_w_0()
                            .max_w(gpui::relative(0.55))
                            .truncate(),
                    )
                },
            );
        let actions = row()
            .when(support.scratch, |line| {
                // A host that refused this phone has one way forward: its card.
                let refused = self.catalog.refused();
                let start = button("new-thread", "New thread");
                let start = if self.screen == Screen::Projects
                    && self.client.is_some()
                    && self.protocol_update.primary_update()
                {
                    start.h(px(arcade::PRIMARY_HEIGHT))
                } else if self.busy {
                    arcade::disabled_keycap(start, palette)
                } else if refused {
                    start.h(px(arcade::PRIMARY_HEIGHT))
                } else {
                    arcade::primary_keycap(start, palette)
                };
                let start = start
                    .flex_1()
                    .min_w_0()
                    .rounded_r_none()
                    .px_1()
                    .disabled(self.busy || refused)
                    .accessibility_label(format!("Start a new thread on {host}"))
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        app.start_new_thread(false, window, cx)
                    }));
                // Draw the caret from pixels. The Android font set is limited.
                let ink = if self.busy || refused {
                    palette.muted
                } else {
                    palette.fg
                };
                let caret =
                    div().flex().flex_col().items_center().children(
                        [12., 8., 4.].map(|width| div().w(px(width)).h(px(2.)).bg(rgb(ink))),
                    );
                let choose = button("new-thread-with", "")
                    .w(px(arcade::PRIMARY_HEIGHT))
                    .h(px(arcade::PRIMARY_HEIGHT))
                    .rounded_l_none()
                    .px_0()
                    .child(caret)
                    .disabled(self.busy || refused)
                    .accessibility_label(format!(
                        "New thread with a different harness or provider on {host}"
                    ))
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        app.start_new_thread(true, window, cx)
                    }));
                let split = div()
                    .flex()
                    .flex_1()
                    .min_w(px(112. * scale + arcade::PRIMARY_HEIGHT))
                    .child(start)
                    .child(choose);
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                let split = super::alignment_test::observe_launch_row(split, true);
                line.child(split)
            })
            .when(support.projects, |line| {
                line.child(
                    button("new-project", "New project")
                        .flex_1()
                        .min_w(px(114. * scale))
                        .h(px(arcade::PRIMARY_HEIGHT))
                        .px_1()
                        // Sit on the same line as the keycap beside it.
                        .pb(px(arcade::KEYCAP_BEVEL))
                        .disabled(self.busy)
                        .accessibility_label(format!("New project on {host}"))
                        .on_click(window.listener_for(entity, |app, _, window, cx| {
                            app.open_new_project(window, cx)
                        })),
                )
            });
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let actions = super::alignment_test::observe_launch_row(actions, false);
        Some(column().gap_1().child(destination).child(actions))
    }

    fn home_header(&self, entity: &gpui::Entity<Self>, window: &Window, cx: &App) -> gpui::Div {
        let palette = Palette::get(cx);
        let mut view = column()
            .pb_2()
            .children(self.saved_home_note(entity, window, cx))
            .children(self.catalog_reconnect_action(entity, window, cx))
            .child(self.file_health(entity, window, cx));
        if self.directory.defined.is_none() {
            return view.child(arcade::card(palette).child(note("Loading projects…", palette)));
        }
        if self.defined().is_empty() {
            view = view.child(
                arcade::card(palette)
                    .items_center()
                    .py(px(18.))
                    .child(self.pet_ox.clone())
                    .child(arcade::eyebrow(palette, Tone::Accent, "NO PROJECTS YET", cx))
                    .child(note(
                        "A project names your work on this host: one or more folders, an optional GitHub repository and rules for its workers. Tap New project below to make one.",
                        palette,
                    )),
            );
        }
        view
    }

    /// The host's projects file: why it cannot be read and how to repair it, or
    /// what the last repair did. Edits stay visible while it is unreadable; the
    /// host refuses them and its sentence shows in the error banner.
    fn file_health(&self, entity: &gpui::Entity<Self>, window: &Window, cx: &App) -> gpui::Div {
        let palette = Palette::get(cx);
        let health = &self.projects_ui.health;
        let mut view = div().flex().flex_col().flex_shrink_0().gap_2();
        if let Some(error) = health.shown_error() {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "PROJECTS FILE",
                error.to_owned(),
                "dismiss-projects-file-error",
                window.listener_for(entity, |app, _, _, cx| {
                    app.projects_ui.health.dismiss_error();
                    cx.notify();
                }),
                cx,
            ));
            if self.directory.support.repair {
                view = view.child(
                    arcade::card(palette)
                        .child(note(
                            "Repair keeps a backup copy of the current file on the host and recovers every project and rule it can. It then lists here everything it dropped.",
                            palette,
                        ))
                        .child(
                            row().child(
                                button("repair-projects", "Repair projects file")
                                    .h(px(arcade::PRIMARY_HEIGHT))
                                    .min_h(px(arcade::PRIMARY_HEIGHT))
                                    .disabled(self.busy)
                                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                                        app.send_edit(
                                            Ok(defined::repair()),
                                            After::Repaired,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                        ),
                );
            }
        }
        if !health.notes.is_empty() {
            view = view.child(
                arcade::card(palette)
                    .child(arcade::eyebrow(palette, Tone::Warning, "REPAIRED", cx))
                    .children(health.notes.iter().map(|line| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.fg))
                            .child(line.clone())
                    }))
                    .child(row().child(
                        button("repair-notes-dismiss", "Dismiss").ghost().on_click(
                            window.listener_for(entity, |app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.projects_ui.health.dismiss();
                                cx.notify();
                            }),
                        ),
                    )),
            );
        }
        view
    }

    #[allow(clippy::too_many_arguments)]
    fn recent_list_row(
        &self,
        row: &RecentRow,
        index: usize,
        project: Option<&Project>,
        offers_project: bool,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let searching = project.is_none() && !self.catalog.query.trim().is_empty();
        match row {
            RecentRow::Section(label, count) => {
                arcade::section_rule(palette, format!("{label} · {count}"), cx).into_any_element()
            }
            RecentRow::OtherWorkers { count, waiting } => {
                let caption = session_tree::other_workers_label(*count, *waiting);
                if searching {
                    return arcade::section_rule(palette, caption, cx).into_any_element();
                }
                let arrow = session_tree::chevron(self.projects_ui.show_other_workers);
                button("other-workers", format!("{arrow} {caption}"))
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(window.listener_for(entity, |app, _, _, cx| {
                        app.projects_ui.show_other_workers = !app.projects_ui.show_other_workers;
                        app.rebuild_recent_rows(cx);
                    }))
                    .into_any_element()
            }
            RecentRow::Thread(node) => {
                let recent = &self.projects_ui.activity[node.item];
                let card = if let Some(project) = project {
                    self.hub_thread_row(
                        index,
                        recent,
                        project.folders.len() > 1,
                        entity,
                        window,
                        cx,
                    )
                } else {
                    self.recent_row(index, recent, offers_project, entity, window, cx)
                        .into_any_element()
                };
                let TreeRow {
                    depth,
                    rollup,
                    expanded,
                    ..
                } = node;
                let indent = if node.role.is_subordinate() {
                    (*depth).clamp(1, 3)
                } else {
                    0
                };
                column()
                    .pl(px(12. * indent as f32))
                    .child(card)
                    .when(rollup.children > 0, |col| {
                        let label = rollup.branch_label(*expanded);
                        if searching {
                            return col.child(arcade::eyebrow(palette, Tone::Muted, label, cx));
                        }
                        let key = node.key.clone();
                        let expanded = *expanded;
                        col.child(
                            button(("recent-workers", index), label)
                                .ghost()
                                .min_h(px(arcade::TOUCH_TARGET))
                                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                                    app.toggle_recent_branch(key.clone(), expanded, cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
        }
    }

    fn recent_row(
        &self,
        index: usize,
        recent: &Recent,
        offers_project: bool,
        entity: &gpui::Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let pending = self.catalog.pending().is_some();
        let has_projects = !self.defined().is_empty();
        let folder = recent.scope.project.clone();
        let join = folder.clone();
        let is_subordinate = recent.role.is_subordinate();
        let title = recent.title.clone();
        let opened = recent.clone();
        let action_key = (recent.scope.clone(), recent.id.clone());
        let actions_open = self.projects_ui.activity_actions.as_ref() == Some(&action_key);
        let project = self
            .defined_owner(&folder)
            .map(|project| project.name.as_str());
        let subtitle = project.map_or_else(
            || defined::compact_path(&folder),
            |name| format!("{name} · {}", defined::compact_path(&folder)),
        );
        let disabled = self.busy || pending;
        let active_bg = arcade::pressed_card_bg(palette);
        let card_bg = if is_subordinate {
            arcade::mix(palette.bg, palette.panel, 55)
        } else {
            palette.panel
        };
        let open = div()
            .id(("recent-open", index))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h(px(arcade::TOUCH_TARGET))
            .justify_center()
            .gap(px(4.))
            .rounded(px(arcade::CONTROL_RADIUS))
            .active(move |style| style.bg(rgb(active_bg)))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.open_catalog_row(opened.scope.clone(), opened.id.clone(), window, cx);
                }
            }))
            .when_some(recent.role_caption(self), |card, text| {
                let tone = match recent.status {
                    catalog::ProjectStatus::NeedsApproval => Tone::Warning,
                    catalog::ProjectStatus::Live => Tone::Success,
                    catalog::ProjectStatus::Idle => Tone::Muted,
                };
                card.child(arcade::eyebrow(palette, tone, text, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, recent.cartridge(), true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(if is_subordinate {
                                gpui::FontWeight::MEDIUM
                            } else {
                                gpui::FontWeight::SEMIBOLD
                            })
                            .text_color(rgb(palette.fg))
                            .child(title),
                    )
                    .children(catalog::status_or_age(
                        palette,
                        recent.status,
                        recent.updated_at,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("›"),
                    ),
            )
            .child(
                div()
                    .pl(px(22.))
                    .min_w_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(subtitle),
            );
        // Quiet and once per folder: the thread is what the row is for.
        let offer = offers_project.then(|| {
            let name = projects::folder_name(&recent.scope.project);
            button(
                ("recent-project-actions", index),
                if actions_open { "Close" } else { "+ Project" },
            )
            .ghost()
            .px_2()
            .text_xs()
            .min_w(px(arcade::TOUCH_TARGET))
            .accessibility_label(if actions_open {
                "Close project choices".to_owned()
            } else {
                format!("Add {name} to a project")
            })
            .disabled(disabled)
            .on_click(window.listener_for(entity, move |app, _, _, cx| {
                app.projects_ui.activity_actions = (!actions_open).then(|| action_key.clone());
                cx.notify();
            }))
        });
        arcade::card(palette)
            .gap(px(8.))
            .bg(rgb(card_bg))
            .border_color(rgb(catalog::status_border(palette, recent.status)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .min_w_0()
                    .child(open)
                    .children(offer),
            )
            .when(offers_project && actions_open, |card| {
                card.child(
                    row()
                        .child(
                            button(
                                ("recent-make-project", index),
                                "New project from this folder",
                            )
                            .flex_1()
                            .disabled(self.busy)
                            .accessibility_label("New project from this folder")
                            .on_click(window.listener_for(
                                entity,
                                move |app, _, window, cx| {
                                    let name = projects::folder_name(&folder);
                                    app.send_edit(
                                        Ok(defined::create_from_folder(&folder)),
                                        After::Home(format!("Made project {name}.")),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .when(has_projects, |row| {
                            row.child(
                                button(("recent-join", index), "Existing project…")
                                    .flex_1()
                                    .disabled(self.busy)
                                    .accessibility_label("Add this folder to an existing project")
                                    .on_click(window.listener_for(
                                        entity,
                                        move |app, _, window, cx| {
                                            app.projects_ui.joining = Some(join.clone());
                                            app.navigate(Screen::AddToProject, window, cx);
                                        },
                                    )),
                            )
                        }),
                )
            })
    }

    /// Threads this host has that the list below may lack: its history is
    /// still being read, or could not be. The saved-copy line at the top says
    /// the same while it shows.
    pub(crate) fn history_notice(
        &self,
        entity: &gpui::Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::Div> {
        if self.screen == Screen::Projects && self.projects_ui.saved_at.is_some() {
            return None;
        }
        // Its own card says what to do; asking for the history again cannot help.
        if self.catalog.refused() {
            return None;
        }
        let palette = Palette::get(cx);
        match &self.projects_ui.history_state {
            History::Loading => Some(column().child(note("Loading earlier threads…", palette))),
            History::Failed(message) => Some(
                column()
                    .child(arcade::banner(
                        palette,
                        Tone::Warning,
                        "EARLIER THREADS",
                        format!(
                            "Earlier threads did not load, so this list is incomplete. {message}"
                        ),
                        cx,
                    ))
                    .child(
                        row()
                            .child(button("retry-activity-history", "Retry").on_click(
                                window.listener_for(entity, |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.load_history(window, cx);
                                    cx.notify();
                                }),
                            ))
                            .child(
                                button("dismiss-activity-history-error", "Dismiss")
                                    .ghost()
                                    .on_click(window.listener_for(entity, |app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.projects_ui.history_state = History::Idle;
                                        cx.notify();
                                    })),
                            ),
                    ),
            ),
            History::Idle | History::Ready => None,
        }
    }

    /// Whether the list can say that something is not on this host.
    pub(crate) fn history_complete(&self) -> bool {
        self.projects_ui.history_fresh
    }

    fn home_footer(
        &self,
        entity: &gpui::Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let (rows, remaining) = self.shown_home_rows();
        let palette = Palette::get(cx);
        let listed = matches!(rows.last(), Some(HomeRow::Recent(_)));
        let searching = self
            .projects_ui
            .home_rows
            .as_ref()
            .is_some_and(|rows| !rows.query.trim().is_empty());
        let notice = self.history_notice(entity, window, cx);
        let unmatched = (searching && !listed && notice.is_none()).then(|| {
            let found_project = rows
                .iter()
                .any(|row| matches!(row, HomeRow::Project(..) | HomeRow::Folder(..)));
            let message = match (self.history_complete(), found_project) {
                (false, _) => "No matches so far. This host's earlier threads are not loaded.",
                (true, true) => "No matching sessions on this host.",
                (true, false) => "No matching sessions or projects on this host.",
            };
            note(message, palette)
        });
        column()
            .when(remaining > 0, |footer| {
                footer.child(
                    button("recent-more", format!("Show more · {remaining}")).on_click(
                        window.listener_for(entity, |app, _, _, cx| {
                            app.projects_ui.shown = app
                                .projects_ui
                                .shown
                                .max(defined::RECENT_PAGE)
                                .saturating_add(defined::RECENT_PAGE);
                            app.sync_home_list();
                            cx.notify();
                        }),
                    ),
                )
            })
            .children(notice)
            .children(unmatched)
            .into_any_element()
    }

    pub(super) fn new_project_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let view = scroll("new-project");
        let Some(form) = self.projects_ui.new_form.as_ref() else {
            return view;
        };
        let busy = self.busy;
        view.child(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "NEW PROJECT", cx))
                .child(note(
                    "Name the work, add the folders on this host it covers, and optionally its GitHub repository. Without one, the host reads the first folder's origin.",
                    palette,
                ))
                .child(label("Name", palette))
                .child(form.name.view(cx))
                .child(label("GitHub repository", palette))
                .child(form.repository.view(cx)),
        )
        .child(arcade::section_rule(
            palette,
            format!("FOLDERS · {}", form.folders.len()),
            cx,
        ))
        .when(form.folders.is_empty(), |view| {
            view.child(note("Add at least one folder from this host.", palette))
        })
        .children(form.folders.iter().enumerate().map(|(index, folder)| {
            let remove = folder.clone();
            arcade::card(palette)
                .child(
                    arcade::mono_well(palette, cx)
                        .child(div().text_xs().child(folder.display().to_string())),
                )
                .child(
                    row().child(
                        button(("new-project-remove", index), "Remove")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(form) = app.projects_ui.new_form.as_mut() {
                                    form.folders.retain(|f| f != &remove);
                                }
                                cx.notify();
                            })),
                    ),
                )
        }))
        .child(
            row().child(
                button("new-project-add-folder", "Add folder")
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.pick_folder(Pick::NewProject, window, cx)
                    })),
            ),
        )
        .child(
            arcade::primary_keycap(button("create-project", "Create project"), palette)
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    let edit = app.projects_ui.new_form.as_ref().map_or_else(
                        || Err("Open New project again.".to_owned()),
                        |form| {
                            defined::create(
                                &form.name.text(cx),
                                &form.repository.text(cx),
                                form.folders.clone(),
                            )
                        },
                    );
                    app.send_edit(edit, After::Created, window, cx);
                })),
        )
        .child(arcade::section_rule(palette, "OPEN A FOLDER ONCE", cx))
        .child(
            arcade::card(palette)
                .child(note(
                    "Browse this host's folders and start a session in one without making a project.",
                    palette,
                ))
                .child(
                    row().child(
                        button("browse-folders", "Browse")
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.projects_ui.pick = None;
                                app.open_browse(window, cx);
                            })),
                    ),
                ),
        )
    }

    pub(super) fn add_to_project_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let view = scroll("add-to-project");
        let Some(folder) = self.projects_ui.joining.clone() else {
            return view;
        };
        let sections = defined::sections(self.defined());
        let busy = self.busy;
        view.child(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "FOLDER", cx))
                .child(
                    arcade::mono_well(palette, cx)
                        .child(div().text_xs().child(folder.display().to_string())),
                )
                .child(note(
                    "Its sessions, past and future, then belong to the project you choose.",
                    palette,
                )),
        )
        .child(arcade::section_rule(palette, "CHOOSE A PROJECT", cx))
        .children(
            sections
                .pinned
                .into_iter()
                .chain(sections.others)
                .enumerate()
                .map(|(index, project)| {
                    let id = project.id.clone();
                    let folder = folder.clone();
                    let name = project.name.clone();
                    let folder_count = project.folders.len();
                    let mut card = arcade::tappable_card(("join-project", index), palette, false)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(if busy {
                                            palette.muted
                                        } else {
                                            palette.fg
                                        }))
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(format!(
                                            "{folder_count} {} ›",
                                            if folder_count == 1 {
                                                "folder"
                                            } else {
                                                "folders"
                                            }
                                        )),
                                ),
                        );
                    if !busy {
                        card = card.on_click(cx.listener(move |app, _, window, cx| {
                            let Some(project) = app.find_project(&id).cloned() else {
                                return;
                            };
                            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                            app.send_edit(
                                defined::add_folder(&project, &folder),
                                After::Home(format!("Added the folder to {}.", project.name)),
                                window,
                                cx,
                            );
                        }));
                    }
                    card
                }),
        )
    }

    /// The folder a new thread in this project starts in.
    fn project_primary_folder(&self, id: &str) -> Option<PathBuf> {
        self.find_project(id)?.folders.first().cloned()
    }

    /// Start a fresh draft in the project's primary folder on the standard or
    /// default route, without a route-picker detour when one is known. A project
    /// whose new sessions start in a worktree gets one of their own instead.
    fn start_project_thread(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.find_project(id).cloned() else {
            return;
        };
        if project.new_session == Some(ox_desk_core::host_protocol::SessionStart::Worktree)
            && self.directory.support.worktrees
            && let Some(source) = project.folders.first().cloned()
        {
            self.start_worktree_thread(source, None, None, window, cx);
            return;
        }
        let Some(folder) = project.folders.first().cloned() else {
            return;
        };
        self.start_thread_in_folder(folder, window, cx);
    }

    /// Start a fresh draft in exactly this folder on the standard or default
    /// route, or ask for the route first.
    fn start_thread_in_folder(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interrupt_tap();
        self.project = Some(folder);
        self.route_pick = RoutePick::NewThread;
        match self.new_thread_route() {
            Start::Open(route, _) => self.open_new_thread_on(route, window, cx),
            Start::Ask { .. } => self.navigate(Screen::Routes, window, cx),
        }
    }

    /// Make a Git worktree for one session of `source` and open a draft in it.
    fn start_worktree_thread(
        &mut self,
        source: PathBuf,
        chosen: Option<Route>,
        report: Option<ox_desk_core::error_report::ErrorReport>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op_id = remote::new_worktree_operation_id();
        self.start_worktree_thread_with_hooks(
            source,
            chosen,
            report,
            op_id,
            Vec::new(),
            false,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn start_worktree_thread_with_hooks(
        &mut self,
        source: PathBuf,
        chosen: Option<Route>,
        report: Option<ox_desk_core::error_report::ErrorReport>,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        self.interrupt_tap();
        self.projects_ui.pending_hooks = None;
        self.projects_ui.hook_details_expanded = false;
        self.busy = true;
        self.error = None;
        let from = self.screen;
        let retry_source = source.clone();
        let retry_chosen = chosen.clone();
        let retry_report = report.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            remote::new_worktree_with_hooks(
                client,
                source,
                None,
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                if app.screen != from
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(remote::WorktreeCreateOutcome::Created(path)) => {
                        app.project = Some(path.clone());
                        app.start_thread_in = Some(path.clone());
                        app.route_pick = RoutePick::NewThread;
                        let route = match chosen {
                            Some(route) => Some(route),
                            None => match app.new_thread_route() {
                                Start::Open(route, _) => Some(route),
                                Start::Ask { .. } => None,
                            },
                        };
                        match (route, report) {
                            (Some(route), Some(report)) => {
                                app.open_error_report(path, route, report, window, cx)
                            }
                            (Some(route), None) => app.connect_scope(
                                Scope {
                                    project: path,
                                    route,
                                },
                                window,
                                cx,
                            ),
                            (None, report) => {
                                app.error_report_route = report;
                                app.navigate(Screen::Routes, window, cx)
                            }
                        }
                    }
                    Ok(remote::WorktreeCreateOutcome::ApprovalRequired(hooks)) => {
                        app.projects_ui.hook_details_expanded = false;
                        app.projects_ui.pending_hooks =
                            Some(PendingMobileHooks::StartWorktreeThread {
                                source: retry_source,
                                chosen: retry_chosen,
                                report: retry_report,
                                operation_id: retry_op,
                                hooks,
                            });
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// One thread row in a Project Hub section: amber for Needs you, green for
    /// Live, quiet otherwise. Tapping opens the thread in one step.
    fn hub_thread_row(
        &self,
        index: usize,
        recent: &Recent,
        several_folders: bool,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let pending = self.catalog.pending().is_some();
        let disabled = self.busy || pending;
        let subordinate = recent.role.is_subordinate();
        let title = recent.title.clone();
        // On a single-folder project the folder is already named in the header,
        // so every row says which harness and provider it runs on instead. A
        // multi-folder project keeps the folder name and adds the route.
        let route = recent.scope.route.label().to_string();
        let subtitle = if several_folders {
            format!("{} · {route}", projects::folder_name(&recent.scope.project))
        } else {
            route
        };
        let opened = recent.clone();
        arcade::tappable_card(("project-thread", index), palette, false)
            .border_color(rgb(catalog::status_border(palette, recent.status)))
            .when(subordinate, |card| {
                card.bg(rgb(arcade::mix(palette.bg, palette.panel, 55)))
            })
            .when_some(recent.role_caption(self), |card, caption| {
                card.child(arcade::eyebrow(palette, Tone::Muted, caption, cx))
            })
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.open_catalog_row(opened.scope.clone(), opened.id.clone(), window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, recent.cartridge(), true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(if subordinate {
                                gpui::FontWeight::MEDIUM
                            } else {
                                gpui::FontWeight::SEMIBOLD
                            })
                            .text_color(rgb(palette.fg))
                            .child(title),
                    )
                    .children(catalog::status_or_age(
                        palette,
                        recent.status,
                        recent.updated_at,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("›"),
                    ),
            )
            .child(
                div()
                    .pl(px(22.))
                    .min_w_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(subtitle),
            )
            .into_any_element()
    }

    pub(super) fn project_screen(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.sync_recent_activity();
        let palette = Palette::get(cx);
        let Some(project) = self
            .projects_ui
            .open
            .as_deref()
            .and_then(|id| self.find_project(id))
        else {
            return scroll("project")
                .child(
                    arcade::card(palette)
                        .child(note("This project is no longer on the host.", palette)),
                )
                .into_any_element();
        };
        if self.projects_ui.show_settings {
            return scroll("project-settings-scroll")
                .child(self.project_controls(project, cx))
                .into_any_element();
        }
        let revision = self.catalog.data_revision();
        if self
            .projects_ui
            .project_rows
            .as_ref()
            .is_none_or(|cached| cached.project != project.id || cached.revision != revision)
        {
            let rows = self.recent_rows(Some(&project.id), "");
            let cached = ProjectRows {
                project: project.id.clone(),
                revision,
                rows,
            };
            self.projects_ui
                .project_list
                .replace(cached.rows.iter().map(RecentRow::key).collect());
            self.projects_ui.project_rows = Some(cached);
        }
        let entity = cx.weak_entity();
        mobile_list(
            self.projects_ui.project_list.list.clone(),
            move |index, window, cx| {
                let Some(entity) = entity.upgrade() else {
                    return div().into_any_element();
                };
                entity.update(cx, |app, cx| app.project_row(index, window, cx))
            },
        )
        .into_any_element()
    }

    fn project_row(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(cached) = &self.projects_ui.project_rows else {
            return div().into_any_element();
        };
        let Some(project) = self.find_project(&cached.project) else {
            return div().into_any_element();
        };
        let palette = Palette::get(cx);
        if index == 0 {
            return self.project_controls(project, cx).pb_2().into_any_element();
        }
        let row = match cached.rows.get(index - 1) {
            Some(row) => {
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                if matches!(row, RecentRow::Thread(_)) {
                    super::scroll_test::record_row(index);
                }
                self.recent_list_row(row, index, Some(project), false, &cx.entity(), window, cx)
            }
            None if cached.rows.is_empty() => arcade::card(palette)
                .child(note(
                    "No threads in this project yet. Start one above.",
                    palette,
                ))
                .into_any_element(),
            None => return div().into_any_element(),
        };
        column().pb_2().child(row).into_any_element()
    }

    fn project_controls(&self, project: &Project, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let view = column();
        let busy = self.busy;
        let pinned = project.pinned_at.is_some();
        let several = project.folders.len() > 1;
        let show_settings = self.projects_ui.show_settings;
        let pin_id = project.id.clone();
        let add_id = project.id.clone();
        let header = arcade::card(palette)
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .child(
                        row()
                            .child(arcade::eyebrow(palette, Tone::Accent, "PROJECT", cx))
                            .when(pinned, |row| {
                                row.child(arcade::status_pill(palette, Tone::Accent, "PINNED", cx))
                            }),
                    )
                    .child(
                        button(
                            "project-settings",
                            if show_settings { "Done" } else { "Settings" },
                        )
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.projects_ui.show_settings = !app.projects_ui.show_settings;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .truncate()
                    .child(project.name.clone()),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(defined::subtitle(project)),
            );
        let mut view = view.child(header);
        if show_settings {
            let folders = project.folders.iter().enumerate().map(|(index, folder)| {
                let open = folder.clone();
                let remove = folder.clone();
                let id = project.id.clone();
                arcade::card(palette)
                    .child(
                        button(("project-folder", index), projects::folder_name(folder))
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.interrupt_tap();
                                app.project = Some(open.clone());
                                app.route_pick = RoutePick::Folder;
                                app.navigate(Screen::Routes, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .truncate()
                            .text_color(rgb(palette.muted))
                            .child(folder.display().to_string()),
                    )
                    .when(several, |card| {
                        card.child(
                            row().child(
                                button(("project-folder-remove", index), "Remove from project")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        let edit = app
                                            .find_project(&id)
                                            .ok_or_else(|| {
                                                "That project is no longer on the host.".to_owned()
                                            })
                                            .and_then(|p| defined::remove_folder(p, &remove));
                                        // Already gone: another device removed it.
                                        if let Some(edit) = edit.transpose() {
                                            app.send_edit(
                                                edit,
                                                After::Stay(Saved::Choice),
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                        )
                    })
            });
            view = view
                .child(arcade::section_rule(
                    palette,
                    format!("FOLDERS · {}", project.folders.len()),
                    cx,
                ))
                .children(folders)
                .child(
                    row().child(
                        button("project-add-folder", "Add folder")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.pick_folder(Pick::Project(add_id.clone()), window, cx);
                            })),
                    ),
                )
                .child(
                    arcade::card(palette).child(
                        row().child(
                            button("project-pin", if pinned { "Unpin" } else { "Pin to top" })
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    let Some(project) = app.find_project(&pin_id).cloned() else {
                                        return;
                                    };
                                    app.send_edit(
                                        Ok(defined::pin(&project, !pinned)),
                                        After::Stay(Saved::Choice),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                    ),
                );
            if let Some(detail) = self
                .projects_ui
                .detail
                .as_ref()
                .filter(|form| form.project == project.id)
            {
                view = view.child(self.detail_section(project, detail, cx));
            }
            if self.directory.support.worker_rules
                && let Some(rules) = self
                    .projects_ui
                    .rules
                    .as_ref()
                    .filter(|form| form.project == project.id)
            {
                view = view.child(self.rules_section(project, rules, cx));
            }
            let delete_id = project.id.clone();
            let name = project.name.clone();
            return view.child(arcade::section_rule(palette, "DELETE", cx)).child(
                arcade::card(palette)
                    .child(note(
                        "Deleting removes only this project's definition. Its folders, files and sessions stay on the host, and its recent threads move to Home's unassigned list.",
                        palette,
                    ))
                    .child(
                        row().child(
                            button("project-delete", "Delete project")
                                .danger()
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                    let Some(project) = app.find_project(&delete_id).cloned()
                                    else {
                                        return;
                                    };
                                    app.send_edit(
                                        Ok(defined::delete(&project)),
                                        After::Home(format!("Deleted the project {name}.")),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                    ),
            );
        }

        let new_thread_id = project.id.clone();
        let route_id = project.id.clone();
        let route_label = match self.new_thread_route() {
            Start::Open(route, _) => new_thread::title(&route),
            Start::Ask { .. } => "Choose route".into(),
        };
        view = view.child(
            arcade::card(palette).child(
                row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        arcade::primary_keycap(
                            button("project-new-thread", "+ New thread").disabled(busy),
                            palette,
                        )
                        .flex_1()
                        .accessibility_label("Start a new thread in this project")
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.start_project_thread(&new_thread_id, window, cx);
                            },
                        )),
                    )
                    .child(
                        button("project-new-thread-route", route_label)
                            .disabled(busy)
                            .accessibility_label("Switch harness and provider for a new thread")
                            .on_click(cx.listener(move |app, _, window, cx| {
                                let Some(folder) = app.project_primary_folder(&route_id) else {
                                    return;
                                };
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.interrupt_tap();
                                app.project = Some(folder);
                                app.route_pick = RoutePick::NewThread;
                                app.navigate(Screen::Routes, window, cx);
                            })),
                    ),
            ),
        );
        if let Some(section) = self.worktrees_section(project, cx) {
            view = view.child(section);
        }
        if !project.repo_actions.is_empty()
            && let Some(primary_folder) = project.folders.first().cloned()
        {
            let mut actions_row = row().flex_wrap().gap_2();
            for (idx, act) in project.repo_actions.iter().enumerate() {
                let folder = primary_folder.clone();
                let action_name = act.name.clone();
                let action_label = act.label.clone();
                actions_row = actions_row.child(
                    button(("project-repo-action", idx), act.label.clone())
                        .min_h(px(arcade::TOUCH_TARGET))
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.run_mobile_project_action(
                                folder.clone(),
                                action_name.clone(),
                                action_label.clone(),
                                None,
                                window,
                                cx,
                            );
                        })),
                );
            }
            view = view
                .child(arcade::section_rule(palette, "ACTIONS", cx))
                .child(actions_row);
            if let Some((tone, msg)) = &self.projects_ui.action_notice {
                view = view.child(arcade::banner_dismiss(
                    palette,
                    *tone,
                    "ACTION",
                    msg.clone(),
                    "dismiss-project-action-notice",
                    cx.listener(|app, _, _, cx| {
                        app.projects_ui.action_notice = None;
                        cx.notify();
                    }),
                    cx,
                ));
            }
        }
        if self.directory.routines {
            let routines_project = project.id.clone();
            view = view.child(
                button("project-routines", "Routines")
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_routines(Some(routines_project.clone()), window, cx);
                    })),
            );
        }
        if let Some(folder) = project.folders.first().cloned() {
            view = view.child(button("project-memory", "Memory").disabled(busy).on_click(
                cx.listener(move |app, _, window, cx| {
                    app.interrupt_tap();
                    app.open_folder_memory(folder.clone(), window, cx);
                }),
            ));
        }
        if several {
            let mut chips = row().flex_wrap().gap_2();
            for (index, folder) in project.folders.iter().enumerate() {
                let open = folder.clone();
                chips = chips.child(
                    button(
                        ("project-folder-chip", index),
                        projects::folder_name(folder),
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.interrupt_tap();
                        app.project = Some(open.clone());
                        app.route_pick = RoutePick::Folder;
                        app.navigate(Screen::Routes, window, cx);
                    })),
                );
            }
            view = view
                .child(arcade::section_rule(palette, "FOLDERS", cx))
                .child(chips);
        }
        view
    }

    fn detail_section(
        &self,
        project: &Project,
        detail: &DetailForm,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let busy = self.busy;
        let (rename_id, repo_id) = (project.id.clone(), project.id.clone());
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .child(arcade::section_rule(palette, "DETAILS", cx))
            .child(
                arcade::card(palette)
                    .child(label("Name", palette))
                    .child(detail.name.view(cx))
                    .child(
                        row().child(
                            button("project-rename", "Save name")
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    let edit = app.projects_ui.detail.as_ref().and_then(|form| {
                                        defined::rename_if_changed(
                                            &rename_id,
                                            &form.opened_name,
                                            &form.name.text(cx),
                                        )
                                    });
                                    if let Some(edit) = edit {
                                        app.send_edit(edit, After::Stay(Saved::Name), window, cx);
                                    }
                                })),
                        ),
                    )
                    .child(label("GitHub repository", palette))
                    .child(detail.repository.view(cx))
                    .child(note(
                        match &project.repository {
                            Some(saved) => format!("Saved as {saved}. Leave it blank to clear it."),
                            None => "Not set. Enter owner/repo or a repository URL.".to_owned(),
                        },
                        palette,
                    ))
                    .child(
                        row().child(
                            button("project-repository", "Save repository")
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    let edit = app.projects_ui.detail.as_ref().and_then(|form| {
                                        defined::repository_if_changed(
                                            &repo_id,
                                            form.opened_repository.as_deref(),
                                            &form.repository.text(cx),
                                        )
                                    });
                                    if let Some(edit) = edit {
                                        app.send_edit(
                                            Ok(edit),
                                            After::Stay(Saved::Repository),
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        ),
                    ),
            )
            .when(self.directory.support.worktrees, |view| {
                let start = project.new_session.unwrap_or_default();
                let checkout_id = project.id.clone();
                let worktree_id = project.id.clone();
                view.child(arcade::section_rule(palette, "SESSIONS", cx))
                    .child(
                        arcade::card(palette)
                            .child(label("New sessions start in", palette))
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        button("session-start-checkout", "Project checkout")
                                            .selected(start == SessionStart::Checkout)
                                            .disabled(busy)
                                            .on_click(cx.listener(move |app, _, window, cx| {
                                                app.send_edit(
                                                    Ok(defined::set_new_session(
                                                        &checkout_id,
                                                        SessionStart::Checkout,
                                                    )),
                                                    After::Stay(Saved::Choice),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        button("session-start-worktree", "New worktree")
                                            .selected(start == SessionStart::Worktree)
                                            .disabled(busy)
                                            .on_click(cx.listener(move |app, _, window, cx| {
                                                app.send_edit(
                                                    Ok(defined::set_new_session(
                                                        &worktree_id,
                                                        SessionStart::Worktree,
                                                    )),
                                                    After::Stay(Saved::Choice),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                            .child(note(
                                "A worktree starts from HEAD under .worktrees/. Uncommitted changes are not copied.",
                                palette,
                            )),
                    )
            })
    }

    /// Edit one choice of the open rules form.
    fn rules_choice(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut RulesDraft)) {
        if let Some(rules) = self.projects_ui.rules.as_mut() {
            change(&mut rules.draft);
        }
        cx.notify();
    }

    fn rules_section(
        &self,
        project: &Project,
        rules: &RulesForm,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let busy = self.busy;
        let draft = &rules.draft;
        // The host's worker routes, plus any saved route it no longer offers.
        let mut routes = defined::worker_routes(&self.directory.routes);
        for saved in draft
            .default_route
            .iter()
            .chain(draft.allowed_routes.iter().flatten())
        {
            if !routes.contains(saved) {
                routes.push(saved.clone());
            }
        }

        let mut results = row().child(
            chip(("rules-results", 0), "Not set", draft.results.is_none())
                .disabled(busy)
                .on_click(cx.listener(|app, _, _, cx| app.rules_choice(cx, |d| d.results = None))),
        );
        for (index, value) in [
            ProjectResults::Branch,
            ProjectResults::Ref,
            ProjectResults::Direct,
        ]
        .into_iter()
        .enumerate()
        {
            results = results.child(
                chip(
                    ("rules-results", index + 1),
                    results_label(value),
                    draft.results == Some(value),
                )
                .disabled(busy)
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.rules_choice(cx, |d| d.results = Some(value))
                })),
            );
        }

        let picking_default = self.projects_ui.rules_picker == Some(RulesRoutePicker::Default);
        let default_selected: Vec<Route> = draft.default_route.clone().into_iter().collect();
        let default_summary = draft
            .default_route
            .as_ref()
            .map(route_picker::compact_route_parts);
        let default_seed = draft.default_route.clone();
        let default_pick: RouteCallback = Rc::new(|app, picked, _, cx| {
            app.rules_choice(cx, |d| d.default_route = Some(picked));
        });
        let default_route = column()
            .when_some(default_summary, |col, (title, subtitle)| {
                let kind = draft
                    .default_route
                    .as_ref()
                    .map(arcade::cartridge_for_route)
                    .unwrap_or(ox_desk_core::cartridge::Cartridge::Codex);
                col.child(
                    arcade::selectable_card(palette, true)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(arcade::cartridge(palette, kind, true))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.fg))
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .pl(px(22.))
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(subtitle),
                        ),
                )
            })
            .when(draft.default_route.is_none(), |col| {
                col.child(note("Not set", palette))
            })
            .child(
                row()
                    .child(
                        button(
                            "rules-route-toggle",
                            if picking_default {
                                "Done choosing"
                            } else if draft.default_route.is_some() {
                                "Change route"
                            } else {
                                "Choose route"
                            },
                        )
                        .flex_1()
                        .selected(picking_default)
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if app.projects_ui.rules_picker == Some(RulesRoutePicker::Default) {
                                    app.projects_ui.rules_picker = None;
                                } else {
                                    app.route_picker.seed(default_seed.as_ref(), window, cx);
                                    app.projects_ui.rules_picker = Some(RulesRoutePicker::Default);
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .when(draft.default_route.is_some(), |row| {
                        row.child(
                            button("rules-route-clear", "Clear")
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.rules_choice(cx, |d| d.default_route = None);
                                })),
                        )
                    }),
            )
            .when(picking_default, |col| {
                col.child(self.route_selector(
                    "rules-default",
                    &routes,
                    draft.default_route.as_ref(),
                    &default_selected,
                    ActionMode::SelectSingle,
                    busy,
                    "The host offers no worker routes.",
                    default_pick,
                    cx,
                ))
            });

        let limited = draft.allowed_routes.is_some();
        let picking_allowed =
            limited && self.projects_ui.rules_picker == Some(RulesRoutePicker::Allowed);
        let mut allowed = row()
            .child(
                chip(("rules-allowed", 0), "Off", !limited)
                    .flex_1()
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, _, cx| {
                        if app.projects_ui.rules_picker == Some(RulesRoutePicker::Allowed) {
                            app.projects_ui.rules_picker = None;
                        }
                        app.rules_choice(cx, |d| d.allowed_routes = None)
                    })),
            )
            .child(
                chip(("rules-allowed", 1), "Only these routes", limited)
                    .flex_1()
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.rules_choice(cx, |d| {
                            d.allowed_routes.get_or_insert_with(Vec::new);
                        })
                    })),
            );
        let mut allowed_routes = column();
        if let Some(chosen) = &draft.allowed_routes {
            if chosen.is_empty() {
                allowed_routes = allowed_routes
                    .child(note("No routes allowed yet. Choose routes below.", palette));
            } else {
                let mut selected_chips = row();
                for (index, route) in chosen.iter().enumerate() {
                    let (title, _) = route_picker::compact_route_parts(route);
                    let value = route.clone();
                    selected_chips = selected_chips.child(
                        chip(("rules-allowed-chosen", index), format!("{title} ×"), true)
                            .disabled(busy)
                            .accessibility_label(format!("Disallow {}", route.label()))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let value = value.clone();
                                app.rules_choice(cx, |d| {
                                    if let Some(list) = d.allowed_routes.as_mut() {
                                        list.retain(|r| r != &value);
                                    }
                                });
                            })),
                    );
                }
                allowed_routes = allowed_routes.child(selected_chips);
            }
            let allowed_seed = chosen.first().cloned();
            let allowed_pick: RouteCallback = Rc::new(|app, picked, _, cx| {
                app.rules_choice(cx, |d| {
                    let list = d.allowed_routes.get_or_insert_with(Vec::new);
                    if let Some(at) = list.iter().position(|r| r == &picked) {
                        list.remove(at);
                    } else {
                        list.push(picked);
                    }
                });
            });
            allowed_routes = allowed_routes
                .child(
                    button(
                        "rules-allowed-toggle",
                        if picking_allowed {
                            "Done editing routes"
                        } else {
                            "Add or remove routes"
                        },
                    )
                    .w_full()
                    .selected(picking_allowed)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.projects_ui.rules_picker == Some(RulesRoutePicker::Allowed) {
                            app.projects_ui.rules_picker = None;
                        } else {
                            app.route_picker.seed(allowed_seed.as_ref(), window, cx);
                            app.projects_ui.rules_picker = Some(RulesRoutePicker::Allowed);
                        }
                        cx.notify();
                    })),
                )
                .when(picking_allowed, |col| {
                    col.child(self.route_selector(
                        "rules-allowed",
                        &routes,
                        chosen.first(),
                        chosen,
                        ActionMode::ToggleMulti,
                        busy,
                        "The host offers no worker routes.",
                        allowed_pick,
                        cx,
                    ))
                });
        }
        allowed = allowed.when(routes.is_empty() && limited, |row| {
            row.child(note("The host offers no worker routes.", palette))
        });

        let mut permission = row().child(
            chip(
                ("rules-permission", 0),
                "Off",
                draft.max_permission.is_none(),
            )
            .disabled(busy)
            .on_click(
                cx.listener(|app, _, _, cx| app.rules_choice(cx, |d| d.max_permission = None)),
            ),
        );
        for (index, level) in Level::ALL.into_iter().enumerate() {
            permission = permission.child(
                chip(
                    ("rules-permission", index + 1),
                    level_label(level),
                    draft.max_permission == Some(level),
                )
                .disabled(busy)
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.rules_choice(cx, |d| d.max_permission = Some(level))
                })),
            );
        }

        let mut approvals = row().child(
            chip(("rules-approvals", 0), "Not set", draft.approvals.is_none())
                .disabled(busy)
                .on_click(
                    cx.listener(|app, _, _, cx| app.rules_choice(cx, |d| d.approvals = None)),
                ),
        );
        for (index, (value, text)) in [
            (WorkerApprovals::Parent, "Parent agent"),
            (WorkerApprovals::Operator, "A person"),
        ]
        .into_iter()
        .enumerate()
        {
            approvals = approvals.child(
                chip(
                    ("rules-approvals", index + 1),
                    text,
                    draft.approvals == Some(value),
                )
                .disabled(busy)
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.rules_choice(cx, |d| d.approvals = Some(value))
                })),
            );
        }

        let read_commands = row().children(
            [
                (None, "Not set"),
                (Some(true), "YOLO parent can answer"),
                (Some(false), "A person"),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (value, label))| {
                chip(
                    ("rules-read-worker-commands", index),
                    label,
                    draft.parent_read_commands == value,
                )
                .disabled(busy)
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.rules_choice(cx, |d| d.parent_read_commands = value)
                }))
            }),
        );

        let mut yolo = row();
        for (index, (value, text)) in [(None, "Not set"), (Some(true), "On"), (Some(false), "Off")]
            .into_iter()
            .enumerate()
        {
            yolo = yolo.child(
                chip(("rules-yolo", index), text, draft.yolo_grant == value)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.rules_choice(cx, |d| d.yolo_grant = value)
                    })),
            );
        }

        let named = rules.named.iter().enumerate().map(|(index, (name, host))| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(name.view(cx))
                .child(host.view(cx))
                .child(
                    row().child(
                        button(("rules-named-remove", index), "Remove rule")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(rules) = app.projects_ui.rules.as_mut()
                                    && index < rules.named.len()
                                {
                                    rules.named.remove(index);
                                }
                                cx.notify();
                            })),
                    ),
                )
        });
        let save_id = project.id.clone();

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .child(arcade::section_rule(palette, "WORKER RULES", cx))
            .child(
                arcade::card(palette)
                    .child(note(
                        "For the OX workers this project's sessions start. Not set keeps what the host does without project rules.",
                        palette,
                    ))
                    .child(label("Placement: default host", palette))
                    .child(rules.placement_default.view(cx))
                    .child(label("Placement: operating system", palette))
                    .child(rules.placement_os.view(cx))
                    .child(label("Background preference", palette))
                    .child(rules.background_placement.view(cx))
                    .child(note("Suggest a named rule for long tasks that can run away from this host. Enter off to disable inherited advice.", palette))
                    .child(label("Named placement rules", palette))
                    .children(named)
                    .child(
                        row().child(
                            button("rules-named-add", "Add rule")
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    let pair = (
                                        Field::new("Rule name", "", window, cx),
                                        Field::new("Host or label:NAME", "", window, cx),
                                    );
                                    if let Some(rules) = app.projects_ui.rules.as_mut() {
                                        rules.named.push(pair);
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(label("Where results are kept", palette))
                    .child(results)
                    .child(label("Days to keep results", palette))
                    .child(rules.result_days.view(cx))
                    .child(label("Default route (advice for the agent)", palette))
                    .child(default_route)
                    .child(label("Default time limit in minutes", palette))
                    .child(rules.max_minutes.view(cx)),
            )
            .child(arcade::section_rule(palette, "GUARDRAILS", cx))
            .child(
                arcade::card(palette)
                    .child(note(
                        "All off by default. They limit the workers an agent starts; a worker you start yourself is not limited.",
                        palette,
                    ))
                    .child(label("Allowed routes", palette))
                    .child(allowed)
                    .child(allowed_routes)
                    .child(label("Most permissive mode", palette))
                    .child(permission)
                    .child(label("Workers per session at once", palette))
                    .child(rules.max_per_parent.view(cx))
                    .child(label("Who answers worker approvals", palette))
                    .child(approvals)
                    .when(self.directory.support.read_worker_commands, |card| {
                        card.child(label("One-time commands from read workers on this host", palette))
                            .child(read_commands)
                    }),
            )
            .child(arcade::section_rule(palette, "YOLO GRANT", cx))
            .child(
                arcade::card(palette)
                    .child(note(
                        "On grants YOLO to the workers and handoffs of every session in this project's folders and all their subdirectories.",
                        palette,
                    ))
                    .child(arcade::banner(
                        palette,
                        Tone::Warning,
                        "YOLO",
                        "Only turn this on for a project whose agents you would let run without permission prompts. Their YOLO workers and handoffs then start without asking, and the session ledger records the project grant as what allowed them.",
                        cx,
                    ))
                    .child(yolo)
                    .when(!project.yolo_grant_folders.is_empty(), |card| {
                        card.child(label("Also granted by codeox.toml", palette)).child(
                            arcade::mono_well(palette, cx).children(
                                project
                                    .yolo_grant_folders
                                    .iter()
                                    .map(|f| div().text_xs().child(f.display().to_string())),
                            ),
                        )
                    }),
            )
            .child(
                row().child(
                    button("rules-save", "Save worker rules")
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            let edit = app.read_rules(&save_id, cx);
                            app.send_edit(edit, After::Stay(Saved::WorkerRules), window, cx);
                        })),
                ),
            )
    }

    /// The rules to save: the host's current copy with only the fields this
    /// person changed since opening the form applied.
    fn read_rules(&self, id: &str, cx: &App) -> Result<ProjectEdit, String> {
        let project = self
            .find_project(id)
            .ok_or_else(|| "That project is no longer on the host.".to_owned())?;
        let rules = self
            .projects_ui
            .rules
            .as_ref()
            .filter(|rules| rules.project == id)
            .ok_or_else(|| "Open the project again.".to_owned())?;
        let mut draft = rules.draft.clone();
        draft.placement_default = rules.placement_default.text(cx);
        draft.placement_os = rules.placement_os.text(cx);
        draft.background_placement = rules.background_placement.text(cx);
        draft.result_max_age_days = rules.result_days.text(cx);
        draft.default_max_minutes = rules.max_minutes.text(cx);
        draft.max_per_parent = rules.max_per_parent.text(cx);
        draft.named = rules
            .named
            .iter()
            .map(|(name, host)| (name.text(cx), host.text(cx)))
            .collect();
        // The host's current rules with only this person's changes applied, so a
        // retry after a refresh keeps what another device saved meanwhile.
        let workers = draft.rebase(&rules.opened, project.workers.as_ref())?;
        Ok(defined::save_workers(id, workers))
    }
}

/// How long Home waits after the host's replies settle before saving them.
const SAVE_HOME_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

fn saved_directory(directory: &remote::Directory) -> SavedDirectory {
    let support = directory.support;
    SavedDirectory {
        projects: directory.projects.clone(),
        checkouts: directory.checkouts.clone(),
        routes: directory.routes.clone(),
        host_name: directory.host_name.clone(),
        support: SavedSupport {
            projects: support.projects,
            worker_rules: support.worker_rules,
            scratch: support.scratch,
            repair: support.repair,
            new_thread_route: support.new_thread_route,
            worktrees: support.worktrees,
            create_folder: support.create_folder,
        },
        routines: directory.routines,
        routine_gates: directory.routine_gates,
        defined: directory.defined.clone(),
        projects_error: directory.projects_error.clone(),
        projects_revision: directory.projects_revision,
        new_thread_route: directory.new_thread_route.clone(),
    }
}

fn restored_directory(saved: SavedDirectory) -> remote::Directory {
    let support = saved.support;
    remote::Directory {
        projects: saved.projects,
        checkouts: saved.checkouts,
        routes: saved.routes,
        host_name: saved.host_name,
        support: defined::Support {
            read_worker_commands: false,
            projects: support.projects,
            worker_rules: support.worker_rules,
            scratch: support.scratch,
            repair: support.repair,
            new_thread_route: support.new_thread_route,
            worktrees: support.worktrees,
            create_folder: support.create_folder,
        },
        routines: saved.routines,
        routine_gates: saved.routine_gates,
        defined: saved.defined,
        projects_error: saved.projects_error,
        projects_revision: saved.projects_revision,
        new_thread_route: saved.new_thread_route,
    }
}

pub(super) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

impl Mobile {
    /// A paired host was just adopted. Paint what Home last showed for it
    /// while the host is asked, and ask for its history beside its directory
    /// instead of after it.
    pub(super) fn open_saved_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(pairing), Some(client)) = (self.pairing.clone(), self.client.as_ref()) else {
            return;
        };
        let identity = client.local_pairing_id().to_owned();
        let origin = self.origin.clone();
        let epoch = self.pairing_epoch;
        let read =
            cx.background_spawn(async move { LaunchCache::load(&pairing, &identity, &origin) });
        self.projects_ui.saved_read = Some(cx.spawn_in(window, async move |this, cx| {
            let Some(saved) = read.await else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                let ui = &app.projects_ui;
                if app.pairing_epoch != epoch || (ui.directory_fresh && ui.history_fresh) {
                    return;
                }
                // What the host has already said stands.
                if !ui.directory_fresh {
                    app.directory = restored_directory(saved.directory);
                }
                if !ui.history_fresh {
                    app.projects_ui.replace_history(saved.activity);
                }
                app.projects_ui.saved_at = Some(saved.saved_at);
                app.projects_ui.invalidate_lists();
                app.catalog.invalidate_rows();
                cx.notify();
            });
        }));
        self.load_history(window, cx);
        self.projects_ui.launch_history.started();
    }

    /// The simulator's saved Home: saved ten minutes ago, with the host's
    /// replies still on their way.
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(super) fn show_fixture_saved_home(&mut self, cx: &mut Context<Self>) {
        self.projects_ui.saved_at = Some(now_millis() - 10 * 60 * 1000);
        self.busy = true;
        cx.notify();
    }

    /// Whether the directory on screen is the saved copy, which a fresh
    /// listing replaces whatever its revision.
    pub(super) fn shows_saved_directory(&self) -> bool {
        self.projects_ui.saved_at.is_some() && !self.projects_ui.directory_fresh
    }

    /// The host's directory arrived.
    pub(super) fn directory_arrived(&mut self, cx: &mut Context<Self>) {
        self.projects_ui.directory_fresh = true;
        self.saved_home_progress(cx);
    }

    /// Once the host's own directory and history are both in, Home no longer
    /// shows anything saved, and what it shows now is saved for next time.
    pub(super) fn saved_home_progress(&mut self, cx: &mut Context<Self>) {
        let ui = &mut self.projects_ui;
        if !(ui.directory_fresh && ui.history_fresh) {
            return;
        }
        if ui.saved_at.take().is_some() {
            cx.notify();
        }
        self.save_home_soon(cx);
    }

    /// Save Home as it is shortly from now. A later call replaces an earlier
    /// one, so a burst of replies is saved once.
    pub(super) fn save_home_soon(&mut self, cx: &mut Context<Self>) {
        let ui = &self.projects_ui;
        if !(ui.directory_fresh && ui.history_fresh) {
            return;
        }
        let (Some(pairing), Some(client)) = (self.pairing.clone(), self.client.as_ref()) else {
            return;
        };
        let identity = client.local_pairing_id().to_owned();
        let origin = self.origin.clone();
        let epoch = self.pairing_epoch;
        self.projects_ui.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_HOME_AFTER).await;
            let Ok(Some((directory, history, live))) = this.update(cx, |app, _| {
                (app.pairing_epoch == epoch).then(|| {
                    (
                        saved_directory(&app.directory),
                        app.projects_ui
                            .history
                            .iter()
                            .filter(|(scope, row)| !app.catalog.archived_id(scope, &row.id))
                            .cloned()
                            .collect::<Vec<_>>(),
                        app.catalog.live_rows(),
                    )
                })
            }) else {
                return;
            };
            cx.background_spawn(async move {
                // A pairing removed meanwhile is not written back.
                let paired = || {
                    crate::credentials::hosts()
                        .is_ok_and(|hosts| hosts.iter().any(|host| host.pairing == pairing))
                };
                let cache =
                    LaunchCache::new(&identity, &origin, now_millis(), directory, &history, live);
                if let Err(error) = cache.save(&pairing, paired) {
                    eprintln!("OX Mobile could not save Home for the next launch: {error}");
                }
            })
            .await;
        }));
    }

    /// The host's catalog is in for the first time since this host was
    /// adopted: save Home with its rows.
    pub(crate) fn catalog_arrived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.projects_ui.catalog_saved, true) {
            self.save_home_soon(cx);
        } else if self.directory.support.projects {
            // Back after an interruption: a session that ended meanwhile is
            // no longer live and is not in the history read before it.
            self.projects_ui.history_fresh = false;
        }
        self.read_missing_home(window, cx);
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        self.retry_tap_when_back(window, cx);
    }

    /// The host's whole list says that no request waits any more.
    pub(crate) fn requests_settled(&mut self, _cx: &mut Context<Self>) {
        #[cfg(target_os = "ios")]
        self.clear_settled_alerts(_cx);
    }

    /// The host answers. Read the parts of Home that failed while it did not.
    pub(super) fn read_missing_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &self.projects_ui;
        if !ui.directory_fresh {
            // Its arrival reads the history too.
            self.refresh_projects(window, cx);
        } else if !ui.history_fresh && !matches!(ui.history_state, History::Loading) {
            self.load_history(window, cx);
        }
    }

    /// The host refused this device: nothing it showed before stays on screen
    /// or on disk.
    pub(super) fn forget_saved_home(&mut self) {
        if let Some(pairing) = &self.pairing {
            crate::launch_cache::clear_pairing(pairing);
        }
        self.projects_ui.save = None;
        // A saved read still in flight must not put the refused host back.
        self.projects_ui.saved_read = None;
        if self.projects_ui.saved_at.take().is_some() {
            if !self.projects_ui.directory_fresh {
                self.directory = remote::Directory::default();
            }
            if !self.projects_ui.history_fresh {
                self.projects_ui.replace_history(Vec::new());
            }
            self.projects_ui.invalidate_lists();
            self.catalog.invalidate_rows();
        }
    }

    /// The line that says Home is a saved copy, while it is one.
    pub(super) fn saved_home_note(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::Div> {
        let saved_at = self.projects_ui.saved_at?;
        let palette = Palette::get(cx);
        let age = ox_desk_core::usage::overview::ago((now_millis() - saved_at) / 1000);
        use crate::launch_cache::Reply;
        let ui = &self.projects_ui;
        let directory = if ui.directory_fresh {
            Reply::Arrived
        } else if self.is_projects_refreshing() || self.busy {
            Reply::Waiting
        } else {
            Reply::Failed
        };
        let history = match ui.history_state {
            _ if ui.history_fresh => Reply::Arrived,
            History::Loading => Reply::Waiting,
            _ => Reply::Failed,
        };
        // While a reply is still due the line says so, and there is nothing to retry.
        let failed = directory != Reply::Waiting
            && history != Reply::Waiting
            && (directory == Reply::Failed || history == Reply::Failed);
        let text = crate::launch_cache::note(&age, directory, history);
        Some(
            row()
                .child(arcade::status_pill(palette, Tone::Muted, "SAVED", cx))
                .child(div().flex_1().min_w(px(160.)).child(note(text, palette)))
                .when(failed, |row| {
                    row.child(
                        button("retry-saved-home", "Retry").on_click(window.listener_for(
                            entity,
                            |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.read_missing_home(window, cx);
                                app.ask_live_list_again();
                                cx.notify();
                            },
                        )),
                    )
                }),
        )
    }
}
