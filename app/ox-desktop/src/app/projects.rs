//! Match project checkouts by the repository identity supplied by their owning hosts.
use super::Workspace;
use crate::{appearance::Palette, kit, workspace_state::Checkout};
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::menu::DropdownMenu as _;
use ox_desk_core::{
    host_protocol::{HookApprovalPrompt, ProjectDirectory},
    store::Route,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(crate) struct NewProjectSession {
    pub project: PathBuf,
    pub route: Route,
}
pub(crate) struct UsedProject(pub PathBuf);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ProjectKey {
    Repository(String),
    Directory(Checkout),
    /// A Projects page row of defined projects. Its folders were chosen by a person, so a
    /// checkout only has to still be listed by its host.
    Defined(crate::defined::RowKey<Option<String>>),
}
impl ProjectKey {
    fn new(location: &Checkout, repo: Option<&String>) -> Self {
        repo.map_or_else(
            || Self::Directory(location.clone()),
            |r| Self::Repository(r.clone()),
        )
    }
}
#[derive(Clone)]
struct Choice {
    checkout: Checkout,
    registration: EntityId,
    host_name: String,
    route: Option<Route>,
}
#[derive(Clone)]
pub(crate) struct TreeStart {
    pub checkout: Checkout,
    pub registration: EntityId,
    pub host_name: String,
    pub repository: Option<String>,
    /// The defined project whose folder this is. Its folders open whatever repository
    /// the project records, as on the Projects page.
    pub defined: Option<String>,
    /// Start in a fresh Git worktree of this checkout instead of the checkout itself.
    pub worktree: bool,
    pub route: Route,
}
impl TreeStart {
    fn key(&self) -> ProjectKey {
        match &self.defined {
            Some(id) => ProjectKey::Defined(crate::defined::RowKey::Host(
                self.checkout.host.clone(),
                id.clone(),
            )),
            None => ProjectKey::new(&self.checkout, self.repository.as_ref()),
        }
    }
}

pub(super) fn available_route(
    routes: &[Route],
    preferred: Option<&Route>,
    remembered: Option<&Route>,
) -> Option<Route> {
    preferred
        .into_iter()
        .chain(remembered)
        .find(|r| routes.contains(r))
        .or_else(|| routes.first())
        .cloned()
}
pub(super) struct Recent(pub crate::workspace_state::ProjectHosts);
impl Global for Recent {}
pub(super) struct Chooser {
    title: String,
    key: ProjectKey,
    choices: Vec<Choice>,
    index: usize,
    request: Option<u64>,
    error: Option<String>,
    previous_focus: Option<FocusHandle>,
}

#[derive(Clone)]
pub(super) enum WorkspaceWorktreeContinuation {
    OpenNewCheckout {
        host: Option<String>,
        source: PathBuf,
        route: Route,
    },
    OpenDraft {
        host: Option<String>,
        host_name: String,
        remote: Option<crate::platform::hosts::SavedHost>,
        source: PathBuf,
        route: Route,
    },
}

#[derive(Clone)]
pub(super) struct PendingWorkspaceWorktree {
    pub continuation: WorkspaceWorktreeContinuation,
    pub operation_id: String,
    pub hooks: Vec<HookApprovalPrompt>,
}

fn project_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |p| p.to_string_lossy().into_owned(),
    )
}
fn hosts_label(choices: &[Choice]) -> String {
    choices
        .iter()
        .map(|c| &*c.host_name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", ")
}
fn preferred(
    choices: &[Choice],
    remembered: Option<&Checkout>,
    current: Option<&Checkout>,
    available: impl Fn(&Choice) -> bool,
) -> usize {
    for loc in remembered.into_iter().chain(current) {
        if let Some(index) = choices
            .iter()
            .position(|c| &c.checkout == loc && available(c))
            .or_else(|| {
                choices
                    .iter()
                    .position(|c| c.checkout.host == loc.host && available(c))
            })
        {
            return index;
        }
    }
    choices.iter().position(available).unwrap_or(0)
}
impl Workspace {
    pub(crate) fn browse_from_navigator(
        &mut self,
        projects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = if projects {
            super::fleet::Page::Projects
        } else {
            super::fleet::Page::Sessions
        };
        self.show_fleet_page(page, window, cx);
    }

    fn project_key(&self, loc: &Checkout, cx: &App) -> Option<ProjectKey> {
        let dir = self.inventory.get(&loc.host)?.read(cx).directory.as_ref()?;
        let project = dir.checkouts.iter().find(|p| p.path == loc.path)?;
        Some(ProjectKey::new(loc, project.repository.as_ref()))
    }
    pub(super) fn remember_project(&self, path: &Path, cx: &mut App) {
        let loc = Checkout {
            host: self.active.clone(),
            path: path.into(),
        };
        if let Some(ProjectKey::Repository(repo)) = self.project_key(&loc, cx)
            && cx.global::<Recent>().0.get(&repo) != Some(&loc)
        {
            cx.global_mut::<Recent>()
                .0
                .insert(repo.clone(), loc.clone());
            crate::workspace_state::remember_checkout(repo, loc);
        }
    }
    /// A host answered an edit of its defined projects: show the result everywhere.
    pub(crate) fn defined_changed(
        &mut self,
        host: &Option<String>,
        edited: &crate::defined::Edited,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.inventory.get(host) {
            entry.update(cx, |inv, cx| inv.set_defined(edited, cx));
        }
        let view = match host {
            None => self.local.clone(),
            Some(id) => self.hosts.get(id).cloned(),
        };
        if let Some(view) = view {
            view.update(cx, |h, cx| h.take_defined(edited, cx));
        }
        cx.notify();
    }
    pub(crate) fn host_name(&self, id: &Option<String>, cx: &App) -> String {
        let entry = self.inventory[id].read(cx);
        let name = entry.display_name();
        if self
            .inventory
            .values()
            .filter(|i| i.read(cx).display_name().eq_ignore_ascii_case(name))
            .nth(1)
            .is_some()
        {
            let origin = entry.link.remote().map_or("This computer".into(), |h| {
                ox_host_web::short_address(&h.origin)
            });
            format!("{name} ({origin})")
        } else {
            name.to_owned()
        }
    }
    pub(crate) fn shared_caption(
        &self,
        host: Option<&str>,
        path: &Path,
        cx: &App,
    ) -> Option<String> {
        let host = host.map(str::to_owned);
        let dir = self.inventory.get(&host)?.read(cx).directory.as_ref()?;
        let repo = dir
            .checkouts
            .iter()
            .find(|p| p.path == path)?
            .repository
            .as_ref()?;
        let mut names: Vec<_> = self
            .inventory
            .iter()
            .filter(|(_, entry)| {
                entry.read(cx).directory.as_ref().is_some_and(|dir| {
                    dir.checkouts
                        .iter()
                        .any(|p| p.repository.as_ref() == Some(repo))
                })
            })
            .map(|(id, _)| self.host_name(id, cx))
            .collect();
        names.sort();
        (names.len() > 1).then(|| names.join(", "))
    }
    fn choice(
        &self,
        host: &Option<String>,
        path: &Path,
        preferred_route: Option<&Route>,
        cx: &App,
    ) -> Option<Choice> {
        let entry = self.inventory.get(host)?;
        let inv = entry.read(cx);
        let dir = inv.directory.as_ref()?;
        let loc = Checkout {
            host: host.clone(),
            path: path.to_path_buf(),
        };
        let opened = match host {
            None => self.local.as_ref(),
            Some(id) => self.hosts.get(id),
        };
        let remembered = opened
            .and_then(|view| view.read(cx).project_route(&loc.path))
            .or_else(|| inv.recent.saved_route(&loc.path));
        let route = available_route(&dir.routes, preferred_route, remembered.as_ref());
        Some(Choice {
            checkout: loc,
            registration: entry.entity_id(),
            host_name: self.host_name(host, cx),
            route,
        })
    }
    fn project_groups(
        &self,
        preferred_route: Option<&Route>,
        cx: &App,
    ) -> BTreeMap<ProjectKey, Vec<Choice>> {
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (host, entry) in &self.inventory {
            let Some(dir) = &entry.read(cx).directory else {
                continue;
            };
            for project in &dir.checkouts {
                let Some(choice) = self.choice(host, &project.path, preferred_route, cx) else {
                    continue;
                };
                let key = ProjectKey::new(&choice.checkout, project.repository.as_ref());
                groups.entry(key).or_default().push(choice);
            }
        }
        for group in groups.values_mut() {
            sort_choices(group, cx);
        }
        groups
    }
    /// The Projects page rows of defined projects, each with the checkouts a new session
    /// can start in: every folder of the row's projects, and the checkouts of the same
    /// repository on hosts that do not define projects.
    fn defined_rows(&self, cx: &App) -> Vec<(crate::defined::Row<Option<String>>, Vec<Choice>)> {
        let mut hosts: Vec<_> = self
            .inventory
            .iter()
            .filter_map(|(id, e)| Some((id.clone(), e.read(cx).defined.as_ref()?.projects.clone())))
            .collect();
        hosts.sort_by(|a, b| a.0.cmp(&b.0));
        crate::defined::rows(hosts)
            .into_iter()
            .map(|row| {
                let mut choices: Vec<_> = row
                    .members
                    .iter()
                    .flat_map(|(host, p)| p.folders.iter().map(move |f| (host, f)))
                    .filter_map(|(host, folder)| self.choice(host, folder, None, cx))
                    .collect();
                // A session in a worktree runs in a checkout inside the project's folder.
                // Offer each one so a new session can join an existing worktree, and so
                // an unarchived thread can open where it lives.
                let folders: Vec<(Option<String>, PathBuf)> = row
                    .members
                    .iter()
                    .flat_map(|(host, p)| p.folders.iter().map(move |f| (host.clone(), f.clone())))
                    .collect();
                for (host, entry) in &self.inventory {
                    let inv = entry.read(cx);
                    for checkout in inv.directory.iter().flat_map(|d| &d.checkouts) {
                        let owned = folders.iter().any(|(folder_host, folder)| {
                            folder_host == host
                                && folder != &checkout.path
                                && ox_desk_core::projects::contains(folder, &checkout.path)
                        });
                        let known = choices
                            .iter()
                            .any(|c| c.checkout.path == checkout.path && &c.checkout.host == host);
                        if owned
                            && !known
                            && let Some(c) = self.choice(host, &checkout.path, None, cx)
                        {
                            choices.push(c);
                        }
                    }
                }
                if let crate::defined::RowKey::Repository(repo) = &row.key {
                    for (host, entry) in &self.inventory {
                        let inv = entry.read(cx);
                        if inv.defined.is_some() {
                            continue;
                        }
                        for checkout in inv.directory.iter().flat_map(|d| &d.checkouts) {
                            if checkout.repository.as_ref() == Some(repo)
                                && let Some(c) = self.choice(host, &checkout.path, None, cx)
                            {
                                choices.push(c);
                            }
                        }
                    }
                }
                sort_choices(&mut choices, cx);
                (row, choices)
            })
            .collect()
    }
    /// Open the project editor for a host's project, or for a new project there.
    fn edit_defined(
        &mut self,
        host: Option<String>,
        project: Option<ox_desk_core::host_protocol::Project>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&host) else {
            return;
        };
        let inv = entry.read(cx);
        let Some(defined) = &inv.defined else {
            return;
        };
        let target = crate::views::project_editor::Target {
            link: inv.link.clone(),
            host_name: self.host_name(&host, cx),
            routes: defined.routes.clone(),
            worker_rules: defined.worker_rules,
            read_worker_commands: defined.read_worker_commands,
            worktrees: defined.worktrees,
            others: defined.projects.clone(),
            revision: defined.revision,
        };
        let mode = match project {
            Some(p) => crate::views::project_editor::Mode::Edit(Box::new(p)),
            None => crate::views::project_editor::Mode::New(Vec::new()),
        };
        let ws = cx.weak_entity();
        self.error = crate::views::project_editor::open(
            target,
            mode,
            move |edited, cx| {
                let _ = ws.update(cx, |ws, cx| ws.defined_changed(&host, edited, cx));
            },
            cx,
        )
        .err();
        cx.notify();
    }
    pub(super) fn open_routines(
        &mut self,
        host: Option<String>,
        project: Option<ox_desk_core::host_protocol::Project>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&host) else {
            return;
        };
        let inv = entry.read(cx);
        let routes = inv
            .defined
            .as_ref()
            .map_or_else(Vec::new, |d| d.routes.clone());
        let current_route = inv
            .defined
            .as_ref()
            .and_then(|d| d.new_thread_route.clone())
            .or_else(|| routes.first().cloned())
            .unwrap_or(Route::CODEX_SUBSCRIPTION);
        let target = crate::views::routines::Target {
            link: inv.link.clone(),
            name: self.host_name(&host, cx),
            project,
            projects: inv
                .defined
                .as_ref()
                .map_or_else(Vec::new, |d| d.projects.clone()),
            routes,
            current_route,
            routine_gates: inv.defined.as_ref().is_some_and(|d| d.routine_gates),
        };
        let owner = cx.weak_entity();
        let handle = w.window_handle();
        let catalog = entry.downgrade();
        self.error = crate::views::routines::open(
            target,
            move |scope, thread, cx| {
                catalog
                    .upgrade()?
                    .read(cx)
                    .native_row(scope, thread)
                    .cloned()
            },
            move |scope, row, cx| {
                let _ = handle.update(cx, |_, w, cx| {
                    let _ = owner.update(cx, |s, cx| {
                        s.open_resolved_result(
                            host.clone(),
                            scope,
                            Some(row.id.clone()),
                            Some(row),
                            w,
                            cx,
                        )
                    });
                    w.activate_window();
                });
            },
            cx,
        )
        .err();
        cx.notify();
    }

    /// Start a thread outside every project on `host`: the host makes its folder, which
    /// then opens as a chosen checkout does, on the route last used there.
    fn new_thread(
        &mut self,
        host: Option<String>,
        chosen: Option<Route>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&host) else {
            return;
        };
        let inv = entry.read(cx);
        let route = match chosen {
            Some(route) => route,
            None => {
                let view = match &host {
                    None => self.local.as_ref(),
                    Some(id) => self.hosts.get(id),
                };
                let in_use = view.map(|v| v.read(cx).active_route(cx));
                let last = inv.recent.saved_route(&inv.recent.project);
                let offered = inv
                    .directory
                    .as_ref()
                    .map_or(&[][..], |d| d.routes.as_slice());
                let default = inv
                    .defined
                    .as_ref()
                    .and_then(|d| d.new_thread_route.as_ref());
                // The same standard route the sidebar and palette pick: a
                // worker harness first, and an API-only host still starts.
                match crate::defined::standard_thread_route(
                    default,
                    offered,
                    in_use.as_ref(),
                    last.as_ref(),
                ) {
                    crate::defined::ThreadRoute::Start(route) => route,
                    crate::defined::ThreadRoute::Ask { unavailable } => {
                        let name = self.host_name(&host, cx);
                        self.error = Some(match unavailable {
                            Some(route) => format!(
                                "{name}: the default for new threads, {}, is not available. Choose a route with New thread with….",
                                route.label()
                            ),
                            None => format!("{name}: choose a route with New thread with…."),
                        });
                        cx.notify();
                        return;
                    }
                }
            }
        };
        let link = inv.link.clone();
        let task = cx.background_spawn(async move { link.new_scratch() });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match result {
                    Ok(path) => s.open_new_checkout(host, path, route, w, cx),
                    Err(e) => s.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// Open a checkout the host just made (a scratch folder or a session's worktree) as
    /// a new draft.
    fn open_new_checkout(
        &mut self,
        host: Option<String>,
        path: PathBuf,
        route: Route,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&host).cloned() else {
            return;
        };
        let inv = entry.read(cx);
        let remote = inv.link.remote().and_then(|previous| {
            cx.global::<crate::preferences::HostDirectory>()
                .0
                .iter()
                .find(|h| h.same_pairing(previous) && h.origin == previous.origin)
                .cloned()
        });
        if let Some(remote) = remote
            && !self.hosts.contains_key(&remote.id)
        {
            self.show_project(remote, path.clone(), route.clone(), w, cx);
        }
        let view = match &host {
            None => self.local.clone(),
            Some(id) => self.hosts.get(id).cloned(),
        };
        if let Some(view) = view {
            self.set_active(host);
            self.show_workbench(cx);
            view.update(cx, |h, cx| h.new_project_draft(path, route, w, cx));
        }
    }
    /// Ask a host to repair its unreadable projects file, then read its projects again.
    fn repair_projects(&mut self, host: Option<String>, cx: &mut Context<Self>) {
        let Some(entry) = self.inventory.get(&host).cloned() else {
            return;
        };
        if !entry.update(cx, |inv, cx| {
            cx.notify();
            inv.repair.start()
        }) {
            return;
        }
        let link = entry.read(cx).link.clone();
        let revision = entry.read(cx).defined.as_ref().and_then(|d| d.revision);
        let task = cx
            .background_spawn(async move { link.edit_project(crate::defined::repair(), revision) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(edited) => {
                        entry.update(cx, |inv, _| inv.repair.finish(Ok(edited.notes.clone())));
                        s.defined_changed(&host, &edited, cx);
                    }
                    Err(e) => {
                        entry.update(cx, |inv, _| inv.repair.finish(Err(e.to_string())));
                    }
                }
                // The listing says whether the file reads now.
                entry.update(cx, |inv, cx| inv.refresh_defined(cx));
                cx.notify();
            });
        })
        .detach();
    }
    /// The Projects page notice for a host whose projects file cannot be read.
    fn projects_file_notice(
        &self,
        host: &Option<String>,
        index: usize,
        p: crate::appearance::Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let entry = self.inventory.get(host)?.clone();
        let inv = entry.read(cx);
        let notice = crate::defined::notice(inv.defined.as_ref()?, &inv.repair)?;
        let name = self.host_name(host, cx);
        let target = host.clone();
        let sentence = notice.sentence.clone();
        Some(crate::views::project_editor::repair_notice(
            p,
            &index.to_string(),
            &notice,
            Some(&name),
            cx.listener(move |s, _, _, cx| s.repair_projects(target.clone(), cx)),
            move |_, _, cx| {
                let sentence = sentence.clone();
                entry.update(cx, |inv, cx| {
                    inv.repair.dismiss_notice(sentence);
                    cx.notify();
                })
            },
        ))
    }
    /// Pin or unpin a row: every project in it, on each host.
    fn pin_row(&mut self, row: &crate::defined::Row<Option<String>>, cx: &mut Context<Self>) {
        let pinned = row.pinned_at().is_none();
        // Several projects of one repository can live on one host. Their edits go to that
        // host in order, each against the revision the previous one returned; different
        // hosts are asked side by side.
        let mut by_host: BTreeMap<Option<String>, Vec<_>> = BTreeMap::new();
        for (host, project) in &row.members {
            if (project.pinned_at.is_some()) != pinned {
                by_host
                    .entry(host.clone())
                    .or_default()
                    .push(crate::defined::pin(project, pinned));
            }
        }
        for (host, edits) in by_host {
            let Some(entry) = self.inventory.get(&host).cloned() else {
                continue;
            };
            let link = entry.read(cx).link.clone();
            let revision = entry.read(cx).defined.as_ref().and_then(|d| d.revision);
            let task = cx.background_spawn(async move {
                crate::defined::in_order(edits, revision, |edit, revision| {
                    link.edit_project(edit, revision)
                })
            });
            cx.spawn(async move |this, cx| {
                let (last, refused) = task.await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(edited) = last {
                        s.defined_changed(&host, &edited, cx);
                    }
                    if let Some(e) = refused {
                        // A stale refusal means another client edited first: read again.
                        entry.update(cx, |inv, cx| inv.refresh_defined(cx));
                        s.error = Some(e.to_string());
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }
    pub(super) fn start_tree_project(
        &mut self,
        start: &TreeStart,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if start.worktree {
            self.start_worktree_session(start, w, cx);
            return;
        }
        let key = start.key();
        let choice = Choice {
            checkout: start.checkout.clone(),
            registration: start.registration,
            host_name: start.host_name.clone(),
            route: Some(start.route.clone()),
        };
        if self.known(&choice, &key, cx) {
            self.choose_project(key, vec![choice], Some(&start.checkout), w, cx);
            self.submit_project(0, w, cx);
        } else {
            self.error =
                Some("This checkout or route changed. Choose an available project.".into());
            cx.notify();
        }
    }
    /// Make a fresh Git worktree on the host and open a draft in it. One session per
    /// worktree, started from the source checkout's committed HEAD.
    fn start_worktree_session(
        &mut self,
        start: &TreeStart,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op_id = uuid::Uuid::new_v4().to_string();
        self.run_workspace_worktree_start(
            WorkspaceWorktreeContinuation::OpenNewCheckout {
                host: start.checkout.host.clone(),
                source: start.checkout.path.clone(),
                route: start.route.clone(),
            },
            op_id,
            Vec::new(),
            false,
            w,
            cx,
        );
    }

    pub(super) fn run_workspace_worktree_start(
        &mut self,
        continuation: WorkspaceWorktreeContinuation,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_worktree_start = None;
        let (host, host_label, source) = match &continuation {
            WorkspaceWorktreeContinuation::OpenNewCheckout { host, source, .. } => {
                (host.clone(), None, source.clone())
            }
            WorkspaceWorktreeContinuation::OpenDraft {
                host,
                host_name,
                source,
                ..
            } => (host.clone(), Some(host_name.clone()), source.clone()),
        };
        let link = self
            .inventory
            .get(&host)
            .map(|entry| entry.read(cx).link.clone());
        let retry_cont = continuation.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            match link {
                Some(link) => link.new_worktree_with_hooks(
                    &source,
                    None,
                    approved_hooks,
                    skip_hooks,
                    Some(operation_id),
                ),
                None => Err(std::io::Error::other(
                    "The host pairing changed. Choose the host again.",
                )),
            }
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                match result {
                    Ok(crate::platform::WorktreeCreateOutcome::Created(path)) => match continuation
                    {
                        WorkspaceWorktreeContinuation::OpenNewCheckout { host, route, .. } => {
                            s.open_new_checkout(host, path, route, w, cx);
                        }
                        WorkspaceWorktreeContinuation::OpenDraft {
                            host,
                            remote,
                            route,
                            ..
                        } => {
                            s.open_draft(host, remote, path, route, w, cx);
                        }
                    },
                    Ok(crate::platform::WorktreeCreateOutcome::ApprovalRequired(hooks)) => {
                        s.pending_worktree_start = Some(PendingWorkspaceWorktree {
                            continuation: retry_cont,
                            operation_id: retry_op,
                            hooks,
                        });
                    }
                    Err(error) => {
                        s.error = Some(match host_label {
                            Some(name) => format!("{name}: {error}"),
                            None => error.to_string(),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn workspace_worktree_hook_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_worktree_start.as_ref()?;
        let p = Palette::get(cx);
        let sha256s: Vec<String> = pending.hooks.iter().map(|h| h.sha256.clone()).collect();
        let approve_cont = pending.continuation.clone();
        let approve_op = pending.operation_id.clone();
        let skip_cont = pending.continuation.clone();
        let skip_op = pending.operation_id.clone();

        let hook_cards = pending.hooks.iter().map(|pr| {
            kit::col()
                .gap(px(kit::SPACE_XS))
                .p(px(kit::SPACE_S))
                .rounded(px(kit::CONTROL_RADIUS))
                .border_1()
                .border_color(rgb(p.line))
                .bg(rgb(p.bg))
                .child(
                    div()
                        .text_size(p.text(crate::appearance::Step::Ui))
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_normal()
                        .text_color(rgb(p.fg))
                        .child(format!("{} · {}", pr.label, pr.command_display)),
                )
                .child(
                    div()
                        .text_size(p.text(crate::appearance::Step::Meta))
                        .whitespace_normal()
                        .text_color(rgb(p.muted))
                        .child(format!("SHA-256: {}", pr.sha256)),
                )
                .when_some(pr.script_excerpt.clone(), |card, excerpt| {
                    card.child(
                        div()
                            .pt(px(2.))
                            .text_size(p.text(crate::appearance::Step::Meta))
                            .whitespace_normal()
                            .text_color(rgb(p.muted))
                            .child(excerpt),
                    )
                })
        });

        Some(
            div()
                .id("workspace-worktree-hook-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.58))
                .flex()
                .justify_center()
                .items_start()
                .py(px(32.))
                .px_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        s.pending_worktree_start = None;
                        cx.notify();
                    }),
                )
                .child(
                    kit::col()
                        .id("workspace-worktree-hook-approval")
                        .w_full()
                        .max_w(px(620.))
                        .max_h((window.viewport_size().height - px(112.)).max(px(180.)))
                        .overflow_y_scroll()
                        .p(px(kit::SPACE_L))
                        .gap(px(kit::SPACE_M))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.warning))
                        .rounded(px(kit::OVERLAY_RADIUS))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            kit::row()
                                .flex_shrink_0()
                                .justify_between()
                                .items_center()
                                .child(
                                    kit::micro_label(p, "REPOSITORY HOOK APPROVAL")
                                        .text_color(rgb(p.warning)),
                                )
                                .child(kit::icon_button(
                                    p,
                                    "close-workspace-worktree-hook-approval",
                                    "×",
                                    "Close",
                                    cx.listener(|s, _, _, cx| {
                                        s.pending_worktree_start = None;
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(kit::small(
                            p,
                            "Approve the exact SHA-256 script content before creating this worktree and starting the session.",
                        ))
                        .children(hook_cards)
                        .child(
                            kit::row()
                                .flex_wrap()
                                .gap(px(kit::SPACE_S))
                                .child(kit::button(
                                    p,
                                    "workspace-worktree-hook-approve",
                                    "Approve SHA-256 & start",
                                    true,
                                    true,
                                    cx.listener(move |s, _, w, cx| {
                                        s.run_workspace_worktree_start(
                                            approve_cont.clone(),
                                            approve_op.clone(),
                                            sha256s.clone(),
                                            false,
                                            w,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(kit::button(
                                    p,
                                    "workspace-worktree-hook-skip",
                                    "Skip hooks",
                                    false,
                                    true,
                                    cx.listener(move |s, _, w, cx| {
                                        s.run_workspace_worktree_start(
                                            skip_cont.clone(),
                                            skip_op.clone(),
                                            Vec::new(),
                                            true,
                                            w,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(kit::button(
                                    p,
                                    "workspace-worktree-hook-cancel",
                                    "Cancel",
                                    false,
                                    true,
                                    cx.listener(|s, _, _, cx| {
                                        s.pending_worktree_start = None;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }
    pub(super) fn pick_for_workbench(
        &mut self,
        request: &NewProjectSession,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = Checkout {
            host: self.active.clone(),
            path: request.project.clone(),
        };
        if let Some(key) = self.project_key(&loc, cx)
            && let Some(choices) = self.project_groups(Some(&request.route), cx).remove(&key)
            && choices
                .iter()
                .any(|c| c.checkout != loc && self.known(c, &key, cx))
        {
            self.choose_project(key, choices, Some(&loc), w, cx);
            return;
        }
        if let Some(view) = self.visible_host() {
            view.update(cx, |h, cx| {
                h.new_project_draft(request.project.clone(), request.route.clone(), w, cx)
            });
            self.remember_project(&request.project, cx);
        }
    }
    fn choose_project(
        &mut self,
        key: ProjectKey,
        choices: Vec<Choice>,
        current: Option<&Checkout>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let last = match &key {
            ProjectKey::Repository(repo)
            | ProjectKey::Defined(crate::defined::RowKey::Repository(repo)) => {
                cx.global::<Recent>().0.get(repo)
            }
            _ => None,
        };
        let index = preferred(&choices, last, current, |c| self.known(c, &key, cx));
        let title = project_name(current.map_or(&choices[0].checkout.path, |c| &c.path));
        self.chooser = Some(Chooser {
            title,
            key,
            choices,
            index,
            request: None,
            error: None,
            previous_focus: w.focused(cx),
        });
        cx.notify();
    }
    fn known(&self, choice: &Choice, key: &ProjectKey, cx: &App) -> bool {
        let Some(entry) = self.inventory.get(&choice.checkout.host) else {
            return false;
        };
        entry.entity_id() == choice.registration
            && entry.read(cx).online()
            && entry
                .read(cx)
                .directory
                .as_ref()
                .is_some_and(|dir| matches_directory(dir, choice, key))
    }
    fn submit_project(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.chooser.as_ref() else {
            return;
        };
        let Some(choice) = picker.choices.get(index).cloned() else {
            return;
        };
        if picker.request.is_some() {
            return;
        }
        if !self.known(&choice, &picker.key, cx) {
            self.chooser.as_mut().unwrap().error = Some(
                "This checkout or route is unavailable. Choose another location or reopen Projects.".into()
            );
            cx.notify();
            return;
        }
        let entry = self.inventory[&choice.checkout.host].clone();
        let link = entry.read(cx).link.clone();
        self.project_request = self.project_request.wrapping_add(1);
        let request = self.project_request;
        let picker = self.chooser.as_mut().unwrap();
        picker.index = index;
        picker.request = Some(request);
        picker.error = None;
        let confirmed = choice.clone();
        let group = picker.key.clone();
        let task = cx.background_spawn(async move {
            let directory = link.check_project(&confirmed.checkout.path)?;
            if matches_directory(&directory, &confirmed, &group)
                && let Some(remote) = link.remote()
            {
                // A saved native session may be known only on its original route. Register
                // the chosen project and route just as the remote folder picker does.
                let actual =
                    remote.choose(&confirmed.checkout.path, confirmed.route.as_ref().unwrap())?;
                if actual != confirmed.checkout.path {
                    return Err(std::io::Error::other("The checkout path changed."));
                }
            }
            Ok(directory)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.finish_project(request, choice, result, w, cx);
            });
        })
        .detach();
        cx.notify();
    }
    fn finish_project(
        &mut self,
        request: u64,
        choice: Choice,
        result: std::io::Result<ProjectDirectory>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.chooser.as_mut().filter(|p| p.request == Some(request)) else {
            return;
        };
        picker.request = None;
        let result = result.and_then(|directory| {
            let entry = self.inventory.get(&choice.checkout.host)
                .filter(|entry| entry.entity_id()==choice.registration && entry.read(cx).online())
                .ok_or_else(|| std::io::Error::other("The host disconnected or was paired again."))?;
            let valid = matches_directory(&directory, &choice, &picker.key);
            entry.update(cx, |inventory,cx| {
                if let Some(known) = &mut inventory.directory {
                    known.routes = directory.routes;
                    known.checkouts.retain(|p| p.path != choice.checkout.path);
                    known.checkouts.extend(directory.checkouts);
                }
                cx.notify();
            });
            if !valid {
                return Err(std::io::Error::other(
                    "The checkout or billing route changed. Reopen Projects to choose its current location."
                ));
            }
            let remote = entry.read(cx).link.remote();
            remote.map(|previous| {
                cx.global::<crate::preferences::HostDirectory>().0.iter()
                    .find(|host|host.same_pairing(previous) && host.origin==previous.origin).cloned()
                    .ok_or_else(||std::io::Error::other("The host pairing changed. Choose the host again."))
            }).transpose()
        });
        match result {
            Err(error) => picker.error = Some(format!("{}: {error}", choice.host_name)),
            Ok(remote) => {
                let route = choice.route.expect("validated project route");
                let Checkout { host, path } = choice.checkout;
                // The Projects page is another way to start a session, so it follows
                // the project's policy too; a checkout already inside `.worktrees`
                // is an existing worktree the person chose to join.
                let policy = self
                    .inventory
                    .get(&host)
                    .and_then(|entry| entry.read(cx).defined.as_ref())
                    .and_then(|d| ox_desk_core::projects::owner(&d.projects, &path))
                    .is_some_and(|p| {
                        p.new_session == Some(ox_desk_core::host_protocol::SessionStart::Worktree)
                    });
                let isolated = path
                    .parent()
                    .and_then(|parent| parent.file_name())
                    .is_some_and(|name| name == ".worktrees");
                if policy && !isolated {
                    let op_id = uuid::Uuid::new_v4().to_string();
                    self.run_workspace_worktree_start(
                        WorkspaceWorktreeContinuation::OpenDraft {
                            host,
                            host_name: choice.host_name.clone(),
                            remote,
                            source: path,
                            route,
                        },
                        op_id,
                        Vec::new(),
                        false,
                        w,
                        cx,
                    );
                    return;
                }
                self.open_draft(host, remote, path, route, w, cx);
            }
        }
        cx.notify();
    }
    /// Open a draft in `path`, on `route`, for the chosen host. A paired host this
    /// desktop has not opened yet is registered first.
    fn open_draft(
        &mut self,
        host: Option<String>,
        remote: Option<crate::platform::hosts::SavedHost>,
        path: PathBuf,
        route: Route,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = remote
            && !self.hosts.contains_key(&remote.id)
        {
            self.show_project(remote, path.clone(), route.clone(), w, cx);
        }
        let view = match &host {
            None => self.local.clone(),
            Some(id) => self.hosts.get(id).cloned(),
        };
        if let Some(view) = view {
            self.set_active(host);
            self.show_workbench(cx);
            view.update(cx, |h, cx| h.new_project_draft(path.clone(), route, w, cx));
            self.remember_project(&path, cx);
        } else if let Some(picker) = &mut self.chooser {
            picker.error = Some("The host pairing changed. Choose the host again.".into());
        }
    }
    fn cancel_project(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.chooser.take().and_then(|p| p.previous_focus) {
            focus.focus(w, cx);
        }
        cx.notify();
    }
    pub(super) fn chooser_key(
        &mut self,
        key: &str,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.chooser.as_mut() else {
            return;
        };
        match key {
            "escape" => self.cancel_project(w, cx),
            "enter" => {
                let index = picker.index;
                self.submit_project(index, w, cx);
            }
            "up" | "down" | "tab" => {
                let n = picker.choices.len();
                if n > 0 && picker.request.is_none() {
                    picker.index = (picker.index
                        + if key == "up" || (key == "tab" && shift) {
                            n - 1
                        } else {
                            1
                        })
                        % n;
                    cx.notify();
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }
    pub(super) fn project_chooser(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.chooser.as_ref().unwrap();
        let p = Palette::get(cx);
        let mut panel = kit::col()
            .id("project-checkouts")
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .gap_2()
            .child(format!("New session in {}", picker.title))
            .child(kit::small(
                p,
                "Choose a checkout · ↑ ↓ to select, Enter to open",
            ));
        for (index, c) in picker.choices.iter().enumerate() {
            let status = if self
                .inventory
                .get(&c.checkout.host)
                .is_some_and(|e| e.read(cx).online())
            {
                ""
            } else {
                " · Offline"
            };
            panel = panel.child(kit::button(
                p,
                ("project-checkout", index),
                format!(
                    "{} · {} · {}{status}",
                    c.host_name,
                    c.checkout.path.display(),
                    c.route
                        .as_ref()
                        .map_or_else(|| "No available route".to_owned(), |r| r.label())
                ),
                picker.index == index,
                picker.request.is_none() && self.known(c, &picker.key, cx),
                cx.listener(move |s, _, w, cx| s.submit_project(index, w, cx)),
            ));
        }
        if picker.request.is_some() {
            panel = panel.child("Opening checkout…");
        }
        if let Some(error) = &picker.error {
            panel = panel.child(kit::banner_tone_dismiss(
                p,
                "project-chooser-error",
                "project-chooser-error-dismiss",
                p.error,
                error.clone(),
                cx.listener(|s, _, _, cx| {
                    if let Some(picker) = s.chooser.as_mut() {
                        picker.error = None;
                        cx.notify();
                    }
                }),
            ));
        }
        panel.child(kit::button(
            p,
            "cancel-project",
            "Cancel",
            false,
            true,
            cx.listener(|s, _, w, cx| s.cancel_project(w, cx)),
        ))
    }
    pub(super) fn projects_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut page = kit::col()
            .id("workspace-projects")
            .flex_1()
            .overflow_y_scroll()
            .gap_2()
            .p_3();
        // Hosts that define projects list those; their other folders are not listed, and
        // their sessions outside every project stay in the sidebar's recent threads.
        let mut capable: Vec<_> = self
            .inventory
            .iter()
            .filter(|(_, e)| e.read(cx).defined.is_some() && e.read(cx).online())
            .map(|(id, _)| (self.host_name(id, cx), id.clone()))
            .collect();
        capable.sort();
        let sole_host = capable.len() == 1;
        let any_capable = !capable.is_empty();
        let mut actions = kit::row().flex_wrap().gap_2();
        for (index, (name, id)) in capable.into_iter().enumerate() {
            if self.inventory[&id]
                .read(cx)
                .defined
                .as_ref()
                .is_some_and(|d| d.scratch)
            {
                let host = id.clone();
                actions = actions.child(kit::button(
                    p,
                    ("new-thread", index),
                    if sole_host {
                        "New thread".to_owned()
                    } else {
                        format!("New thread on {name}")
                    },
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| s.new_thread(host.clone(), None, w, cx)),
                ));
                let routes = self.inventory[&id]
                    .read(cx)
                    .defined
                    .as_ref()
                    .map(crate::defined::thread_routes)
                    .unwrap_or_default();
                let ws = cx.weak_entity();
                let host = id.clone();
                actions = actions.child(
                    kit::button(
                        p,
                        ("new-thread-with", index),
                        "New thread with…",
                        false,
                        !routes.is_empty(),
                        |_, _, _| {},
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        for (route, default) in &routes {
                            let (ws, host, r) = (ws.clone(), host.clone(), route.clone());
                            let label = if *default {
                                format!("{} · default", route.label())
                            } else {
                                route.label()
                            };
                            menu = menu.item(kit::menu_item(label).on_click(move |_, w, cx| {
                                let _ = ws.update(cx, |s, cx| {
                                    s.new_thread(host.clone(), Some(r.clone()), w, cx)
                                });
                            }));
                        }
                        menu
                    }),
                );
            }
            let label = if sole_host {
                "New project".to_owned()
            } else {
                format!("New project on {name}")
            };
            actions = actions.child(kit::button(
                p,
                ("new-defined-project", index),
                label,
                false,
                true,
                cx.listener(move |s, _, _, cx| s.edit_defined(id.clone(), None, cx)),
            ));
        }
        page = page.child(actions);
        let mut hosts: Vec<_> = self.inventory.keys().cloned().collect();
        hosts.sort();
        for (index, host) in hosts.iter().enumerate() {
            if let Some(notice) = self.projects_file_notice(host, index, p, cx) {
                page = page.child(notice);
            }
        }
        let defined = self.defined_rows(cx);
        let any_defined = !defined.is_empty();
        let covered: BTreeSet<_> = defined
            .iter()
            .filter_map(|(row, _)| match &row.key {
                crate::defined::RowKey::Repository(r) => Some(r.clone()),
                _ => None,
            })
            .collect();
        for (index, (row, choices)) in defined.into_iter().enumerate() {
            let mut title = kit::col()
                .flex_1()
                .min_w_0()
                .child(if row.pinned_at().is_some() {
                    format!("★ {}", row.name())
                } else {
                    row.name().to_owned()
                });
            if let Some(repo) = row.repository() {
                title = title.child(kit::small(p, repo.to_owned()));
            }
            for (host, project) in &row.members {
                title = title.child(kit::small(
                    p,
                    format!(
                        "{} · {}",
                        self.host_name(host, cx),
                        crate::defined::folders_label(project)
                    ),
                ));
            }
            let key = ProjectKey::Defined(row.key.clone());
            let start_choices = choices.clone();
            let name = row.name().to_owned();
            let mut line = kit::row()
                .items_center()
                .gap_2()
                .child(title)
                .child(kit::button(
                    p,
                    ("start-defined", index),
                    "New session",
                    false,
                    choices.iter().any(|c| self.known(c, &key, cx)),
                    cx.listener(move |s, _, w, cx| {
                        let sole = start_choices.len() == 1;
                        s.choose_project(key.clone(), start_choices.clone(), None, w, cx);
                        if let Some(chooser) = &mut s.chooser {
                            chooser.title.clone_from(&name);
                        }
                        if sole {
                            s.submit_project(0, w, cx);
                        }
                    }),
                ));
            let pin_row = row.clone();
            line = line.child(kit::button(
                p,
                ("pin-defined", index),
                if row.pinned_at().is_some() {
                    "Unpin"
                } else {
                    "Pin"
                },
                false,
                true,
                cx.listener(move |s, _, _, cx| s.pin_row(&pin_row, cx)),
            ));
            let several = row.members.len() > 1;
            for (member, (host, project)) in row.members.iter().enumerate() {
                let label = if several {
                    format!("Edit on {}", self.host_name(host, cx))
                } else {
                    "Edit".to_owned()
                };
                let (routine_host, routine_project) = (host.clone(), project.clone());
                line = line.child(kit::button(
                    p,
                    SharedString::from(format!("project-routines-{index}-{member}")),
                    if several {
                        format!("Routines on {}", self.host_name(host, cx))
                    } else {
                        "Routines".to_owned()
                    },
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| {
                        s.open_routines(routine_host.clone(), Some(routine_project.clone()), w, cx)
                    }),
                ));
                let (host, project) = (host.clone(), project.clone());
                line = line.child(kit::button(
                    p,
                    SharedString::from(format!("edit-defined-{index}-{member}")),
                    label,
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.edit_defined(host.clone(), Some(project.clone()), cx)
                    }),
                ));
            }
            page = page.child(line);
        }
        let legacy_hosts: BTreeSet<_> = self
            .inventory
            .iter()
            .filter(|(_, e)| e.read(cx).defined.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        let mut rows: Vec<_> = self
            .project_groups(None, cx)
            .into_iter()
            .filter(|(key, _)| !matches!(key, ProjectKey::Repository(r) if covered.contains(r)))
            .filter_map(|(key, mut group)| {
                group.retain(|c| legacy_hosts.contains(&c.checkout.host));
                (!group.is_empty()).then_some((key, group))
            })
            .collect();
        rows.sort_by_cached_key(|(_, group)| project_name(&group[0].checkout.path).to_lowercase());
        if rows.is_empty() && !any_defined {
            page = page.child(kit::small(
                p,
                if any_capable {
                    "No projects yet. Choose New project, or run ox host project create on a host."
                } else {
                    "No projects reported yet. Open a folder on a host or register it with ox host project add."
                },
            ));
        }
        for (index, (key, group)) in rows.into_iter().enumerate() {
            let name = project_name(&group[0].checkout.path);
            let heading = format!("{name} · {}", hosts_label(&group));
            let detail = (group.len() == 1).then(|| {
                let c = &group[0];
                format!(
                    "{} · {}",
                    c.checkout.path.display(),
                    c.route
                        .as_ref()
                        .map_or_else(|| "No available route".into(), |r| r.label().to_string())
                )
            });
            let mut title = kit::col().child(heading);
            if let Some(detail) = detail {
                title = title.child(kit::small(p, detail));
            }
            page = page.child(
                kit::row()
                    .items_center()
                    .gap_2()
                    .child(title)
                    .child(kit::button(
                        p,
                        ("start-project", index),
                        "New session",
                        false,
                        group.iter().any(|c| self.known(c, &key, cx)),
                        cx.listener(move |s, _, w, cx| {
                            let sole = group.len() == 1;
                            s.choose_project(key.clone(), group.clone(), None, w, cx);
                            if sole {
                                s.submit_project(0, w, cx);
                            }
                        }),
                    )),
            );
        }
        for (id, entry) in &self.inventory {
            let inv = entry.read(cx);
            if inv.online() && inv.legacy_projects {
                page = page.child(kit::small(
                    p,
                    format!(
                        "Update {} to list its projects here.",
                        self.host_name(id, cx)
                    ),
                ));
            }
        }
        page
    }
}
/// This computer first, then by host name and checkout; hosts in the
/// operator's order once they chose one.
fn sort_choices(group: &mut Vec<Choice>, cx: &App) {
    group.sort_by(|a, b| {
        (&a.checkout.host.is_some(), &a.host_name, &a.checkout).cmp(&(
            &b.checkout.host.is_some(),
            &b.host_name,
            &b.checkout,
        ))
    });
    *group =
        crate::app::overview::ordered(cx, std::mem::take(group), |choice| &choice.checkout.host);
}
fn matches_directory(dir: &ProjectDirectory, choice: &Choice, key: &ProjectKey) -> bool {
    choice
        .route
        .as_ref()
        .is_some_and(|r| dir.routes.contains(r))
        && dir.checkouts.iter().any(|p| {
            p.path == choice.checkout.path
                && (matches!(key, ProjectKey::Defined(_))
                    || ProjectKey::new(&choice.checkout, p.repository.as_ref()) == *key)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::ProjectCheckout;

    fn location(host: Option<&str>, path: &str) -> Checkout {
        Checkout {
            host: host.map(str::to_owned),
            path: path.into(),
        }
    }
    fn choice(checkout: Checkout) -> Choice {
        Choice {
            checkout,
            registration: 1u64.into(),
            host_name: "Build".into(),
            route: Some(Route::CODEX_SUBSCRIPTION),
        }
    }
    #[::core::prelude::v1::test]
    fn local_paths_never_identify_shared_projects() {
        let laptop = location(None, "/work/ox");
        let studio = location(Some("studio"), "/work/ox");
        assert_ne!(
            ProjectKey::new(&laptop, None),
            ProjectKey::new(&studio, None)
        );
        assert_ne!(
            ProjectKey::new(&laptop, Some(&"first".into())),
            ProjectKey::new(&studio, Some(&"fork".into()))
        );
        let other = location(Some("studio"), "/home/build/source");
        assert_eq!(
            ProjectKey::new(&laptop, Some(&"first".into())),
            ProjectKey::new(&other, Some(&"first".into()))
        );
    }
    #[::core::prelude::v1::test]
    fn prefer_the_last_checkout_then_the_last_host_then_the_current_checkout() {
        let local = location(None, "/work/project");
        let studio = location(Some("studio"), "/work/one");
        let second = location(Some("studio"), "/work/two");
        let choices = [
            choice(local.clone()),
            choice(studio.clone()),
            choice(second.clone()),
        ];
        assert_eq!(
            preferred(&choices, Some(&second), Some(&local), |c| c
                .checkout
                .host
                .is_none()),
            0
        );
        assert_eq!(
            preferred(&choices, Some(&second), Some(&local), |_| true),
            2
        );
        assert_eq!(
            preferred(
                &choices,
                Some(&location(Some("studio"), "/former")),
                Some(&local),
                |_| true
            ),
            1
        );
        assert_eq!(
            preferred(
                &choices,
                Some(&location(Some("removed"), "/former")),
                Some(&second),
                |_| true
            ),
            2
        );
    }
    #[::core::prelude::v1::test]
    fn a_defined_projects_folder_starts_whatever_repository_the_project_records() {
        let checkout = location(Some("studio"), "/work/ox");
        let dir = ProjectDirectory {
            routes: vec![Route::CODEX_SUBSCRIPTION],
            checkouts: vec![ProjectCheckout {
                path: checkout.path.clone(),
                repository: Some("actual-origin".into()),
            }],
            projects: vec![],
            projects_error: None,
            projects_revision: None,
            new_thread_route: None,
        };
        let start = |repository: Option<&str>, defined: Option<&str>| TreeStart {
            checkout: checkout.clone(),
            registration: 1u64.into(),
            host_name: "Studio".into(),
            repository: repository.map(str::to_owned),
            defined: defined.map(str::to_owned),
            worktree: false,
            route: Route::CODEX_SUBSCRIPTION,
        };
        let chosen = choice(checkout.clone());
        // The project's repository was cleared, or set by hand to another one.
        for recorded in [None, Some("set-by-hand")] {
            assert!(matches_directory(
                &dir,
                &chosen,
                &start(recorded, Some("p1")).key()
            ));
            // Checked as a plain checkout, the same start would be refused.
            if recorded.is_some() {
                assert!(!matches_directory(
                    &dir,
                    &chosen,
                    &start(recorded, None).key()
                ));
            }
        }
        // A folder the host no longer lists, or a route it no longer offers, still is.
        let mut gone = dir.clone();
        gone.checkouts.clear();
        assert!(!matches_directory(
            &gone,
            &chosen,
            &start(None, Some("p1")).key()
        ));
        let mut moved = chosen.clone();
        moved.route = Some(Route::codex_api("fixture/model".into()));
        assert!(!matches_directory(
            &dir,
            &moved,
            &start(None, Some("p1")).key()
        ));
    }
    #[::core::prelude::v1::test]
    fn validate_both_the_origin_and_the_requested_billing_route() {
        let location = location(Some("studio"), "/work/ox");
        let chosen = choice(location.clone());
        let key = ProjectKey::Repository("repo".into());
        let mut dir = ProjectDirectory {
            routes: vec![Route::CODEX_SUBSCRIPTION],
            checkouts: vec![ProjectCheckout {
                path: location.path,
                repository: Some("repo".into()),
            }],
            projects: vec![],
            projects_error: None,
            projects_revision: None,
            new_thread_route: None,
        };
        assert!(matches_directory(&dir, &chosen, &key));
        dir.routes = vec![Route::codex_api("fixture/model".into())];
        assert!(!matches_directory(&dir, &chosen, &key));
        dir.routes = vec![Route::CODEX_SUBSCRIPTION];
        dir.checkouts[0].repository = Some("fork".into());
        assert!(!matches_directory(&dir, &chosen, &key));
    }
}
