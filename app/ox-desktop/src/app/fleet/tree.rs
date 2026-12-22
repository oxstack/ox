//! Navigation rows that surround the current host's native thread list.
use super::{Destination, Inventory};
use crate::defined::Group;
use crate::{
    app::Workspace,
    appearance::{Palette, Step},
    kit,
    sidebar_state::{SidebarState, ThreadMetaKey},
};
use gpui::{prelude::FluentBuilder, *};

pub(crate) mod overview;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io,
    path::Path,
};

#[derive(Default)]
pub(crate) struct Expansion {
    hosts: HashMap<EntityId, bool>,
    projects: HashMap<(EntityId, Group), bool>,
}
impl Expansion {
    pub(super) fn retain(&mut self, live: &HashSet<EntityId>) {
        self.hosts.retain(|host, _| live.contains(host));
        self.projects.retain(|(host, _), _| live.contains(host));
    }
    pub(crate) fn activate(&mut self, id: EntityId) {
        self.hosts.remove(&id);
    }
}

#[derive(Clone)]
enum Action {
    Host(bool),
    Project(Group, bool),
    Session(Destination),
    Message,
    Detached,
    /// A heading of the All hosts overview: a band or a host.
    Band,
    /// The collapsed workers of a lead in the All hosts overview.
    Workers(Destination, bool),
    /// A host's ordinary Home, from the end of its overview group.
    HostHome,
}
pub(crate) struct TreeRow {
    host: Option<String>,
    registration: EntityId,
    title: String,
    detail: String,
    tooltip: String,
    action: Action,
    status: Option<u32>,
    policy: Option<&'static str>,
    muted: bool,
    enabled: bool,
    new_project: Option<crate::app::projects::TreeStart>,
    depth: usize,
    /// A short trailing state or time, in its colour.
    badge: Option<(String, u32)>,
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Inventory {
    fn summary(&self, p: Palette) -> (String, u32) {
        if !self.online {
            return (
                self.status(),
                match self.error {
                    Some(io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) => p.warning,
                    None => p.accent,
                    _ => p.muted,
                },
            );
        }
        let summary = self
            .info
            .as_ref()
            .and_then(|i| i.resources.as_ref())
            .map_or_else(
                || "Connected".to_owned(),
                |r| {
                    format!(
                        "{} · load {:.1} · {:.1} GiB free",
                        r.os,
                        r.load_one_minute,
                        r.available_memory as f64 / 1_073_741_824.
                    )
                },
            );
        (summary, p.success)
    }
}

/// The Host tree's hosts: in the operator's order once they chose one,
/// otherwise this computer first, then by name. The active host stays last
/// either way, so peer headers stay reachable above a long active thread
/// history and its own thread list, drawn below the tree, stays under its
/// heading.
fn tree_order<'a, T>(
    mut entries: Vec<(&'a Option<String>, T)>,
    name: impl Fn(&T) -> String,
    active: &Option<String>,
    choices: &ox_desk_core::overview::choices::Choices,
) -> Vec<(&'a Option<String>, T)> {
    entries.sort_by_cached_key(|(id, e)| (id.is_some(), name(e), (*id).clone()));
    let mut entries = choices.ordered(entries, |(id, _)| id);
    // Stable: the peers keep the order above.
    entries.sort_by_key(|(id, _)| *id == active);
    entries
}

pub(crate) struct Current<'a> {
    pub sidebar: &'a SidebarState,
    pub native_projects: HashSet<&'a Path>,
    pub project: &'a Path,
    pub route: &'a ox_desk_core::store::Route,
    pub thread: Option<&'a str>,
}
struct ProjectRows<'a> {
    expansion: &'a Expansion,
    native: bool,
    current: Option<&'a Current<'a>>,
    sidebar: &'a SidebarState,
    remembered: Option<&'a crate::views::host::Host>,
    filter: &'a str,
    repositories: &'a HashMap<&'a str, BTreeSet<String>>,
}
impl Workspace {
    pub(crate) fn tree_rows(
        &self,
        active: &Option<String>,
        filter: &str,
        active_sidebar: Option<Current<'_>>,
        cx: &App,
    ) -> (Vec<TreeRow>, bool) {
        if !self.inventory.keys().any(Option::is_some) {
            return (Vec::new(), true);
        }
        let p = Palette::get(cx);
        let settings = cx
            .try_global::<crate::app::overview::Settings>()
            .cloned()
            .unwrap_or_default();
        let entries = tree_order(
            self.inventory.iter().collect(),
            |e| e.read(cx).display_name().to_lowercase(),
            active,
            &settings,
        );
        let mut repositories: HashMap<&str, BTreeSet<String>> = HashMap::new();
        for (host, entry) in &entries {
            let name = self.host_name(host, cx);
            if let Some(dir) = &entry.read(cx).directory {
                for checkout in &dir.checkouts {
                    if let Some(repo) = checkout.repository.as_deref() {
                        repositories.entry(repo).or_default().insert(name.clone());
                    }
                }
            }
        }
        let mut rows = Vec::new();
        let mut native = false;
        for (id, entry) in entries {
            let reg = entry.entity_id();
            let inv = entry.read(cx);
            let current = active == id;
            let open = self.tree.hosts.get(&reg).copied().unwrap_or(current);
            let (detail, color) = inv.summary(p);
            let name = self.host_name(id, cx);
            let policy = inv
                .info
                .as_ref()
                .and_then(|i| i.mode_policy)
                .filter(|p| *p != ox_desk_core::host_policy::HostPolicy::FollowInterface);
            // The rest of the window calls this computer by that name, not by its own.
            let title = if id.is_none() {
                "This computer".to_owned()
            } else {
                name.clone()
            };
            rows.push(TreeRow {
                host: id.clone(),
                registration: reg,
                title,
                detail,
                tooltip: format!("{name} · {}", inv.status()),
                action: Action::Host(open),
                status: Some(color),
                policy: policy.map(|p| p.label()),
                muted: !inv.online,
                enabled: true,
                new_project: None,
                depth: 0,
                badge: None,
            });
            if !open {
                continue;
            }
            let active_native = current && (inv.online || inv.error.is_none());
            native |= active_native;
            if active_native
                && active_sidebar.as_ref().is_none_or(|c| {
                    c.sidebar.grouping != crate::sidebar_state::GroupingMode::Folders
                })
            {
                continue;
            }
            // The rendering Host supplies its sidebar directly to avoid borrowing it twice.
            let other = (!current)
                .then(|| match id {
                    Some(id) => self.hosts.get(id),
                    None => self.local.as_ref(),
                })
                .flatten();
            let sidebar = other.map_or(&inv.saved_sidebar, |h| h.read(cx).sidebar_state());
            let focused = active_sidebar.as_ref().filter(|_| current);
            rows.extend(peer_projects(
                entry,
                ProjectRows {
                    expansion: &self.tree,
                    native: active_native,
                    current: focused,
                    sidebar: focused.map_or(sidebar, |c| c.sidebar),
                    remembered: other.map(|h| h.read(cx)),
                    filter,
                    repositories: &repositories,
                },
                cx,
            ));
        }
        (rows, native)
    }
}

fn peer_projects(entry: &Entity<Inventory>, options: ProjectRows<'_>, cx: &App) -> Vec<TreeRow> {
    let ProjectRows {
        expansion,
        native,
        current,
        sidebar,
        remembered,
        filter,
        repositories,
    } = options;
    let mut output = Vec::new();
    let inv = entry.read(cx);
    let id = inv.link.remote().map(|h| h.id.clone());
    let reg = entry.entity_id();
    let mut projects = BTreeMap::<Group, Vec<_>>::new();
    let mut registered = HashMap::new();
    let defined = inv.defined.as_ref();
    if let Some(defined) = defined {
        // A host that defines projects lists them, not every folder it has seen.
        let shown_natively = |project: &ox_desk_core::host_protocol::Project| {
            native
                && current.is_some_and(|c| {
                    std::iter::once(c.project)
                        .chain(c.native_projects.iter().copied())
                        .any(|path| {
                            ox_desk_core::projects::owner(&defined.projects, path)
                                .is_some_and(|o| o.id == project.id)
                        })
                })
        };
        for project in &defined.projects {
            if !shown_natively(project) {
                projects
                    .entry(Group::Project(project.id.clone()))
                    .or_default();
            }
        }
    } else if let Some(dir) = &inv.directory {
        for checkout in &dir.checkouts {
            if native
                && current.is_some_and(|c| {
                    c.project == checkout.path
                        || c.native_projects.contains(checkout.path.as_path())
                })
            {
                continue;
            }
            registered.insert(&checkout.path, checkout.repository.as_deref());
            projects
                .entry(Group::Folder(checkout.path.clone()))
                .or_default();
        }
    }
    let sessions = if native {
        // The active workbench already renders its own sessions, pins and sections.
        // Only add registered folders with no native list entry.
        let occupied: HashSet<_> = inv
            .projects
            .iter()
            .filter(|(_, p)| !p.titles.is_empty())
            .map(|(scope, _)| &scope.project)
            .chain(inv.saved.keys().map(|scope| &scope.project))
            .collect();
        projects
            .retain(|group, _| !matches!(group, Group::Folder(path) if occupied.contains(path)));
        Vec::new()
    } else {
        inv.rows(false)
    };
    let mut candidates = Vec::new();
    for (scope, thread, mut title) in sessions {
        let Some(thread) = thread else {
            continue;
        };
        let meta = sidebar.thread(&ThreadMetaKey::new(
            scope.project.clone(),
            scope.route.runtime,
            thread.clone(),
        ));
        // A session that asks for something shows even after it was removed from the list.
        let waits = inv
            .projects
            .get(&scope)
            .is_some_and(|project| project.waiting.contains(&thread));
        if meta.is_some_and(|m| m.hidden) && !waits {
            continue;
        }
        if let Some(custom) = meta.and_then(|m| m.custom_title.as_ref()) {
            title.clone_from(custom);
        }
        let updated = inv.native_row(&scope, &thread).map_or(0, |r| r.updated_at);
        let route = scope.route.label();
        let lineage = inv.lineage(&scope, &thread);
        let target = Destination {
            host: id.clone(),
            registration: reg,
            scope: Some(scope.clone()),
            thread: Some(thread),
        };
        candidates.push((std::cmp::Reverse(updated), title, route, target, lineage));
    }
    let query = filter.trim().to_lowercase();
    candidates
        .sort_by(|a, b| (&a.0, &a.1, &a.2, &a.3.thread).cmp(&(&b.0, &b.1, &b.2, &b.3.thread)));
    let exact: HashMap<_, _> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, (_, _, _, target, _))| {
            Some(((target.scope.as_ref()?, target.thread.as_deref()?), i))
        })
        .collect();
    let mut by_project = HashMap::new();
    let mut by_runtime = HashMap::new();
    let groups: Vec<_> = candidates
        .iter()
        .enumerate()
        .map(|(i, (_, _, _, target, _))| {
            let scope = target.scope.as_ref().expect("session scope");
            let id = target.thread.as_deref().expect("session id");
            crate::session_forest::record_candidate(&mut by_runtime, (scope.route.runtime, id), i);
            for runtime in [Some(scope.route.runtime), None] {
                crate::session_forest::record_candidate(
                    &mut by_project,
                    (&scope.project, id, runtime),
                    i,
                );
            }
            crate::defined::group(defined, &scope.project)
        })
        .collect();
    let label = |group: &Group| match group {
        Group::Folder(path) => project_name(path),
        Group::Project(id) => defined
            .and_then(|d| d.find(id))
            .map_or_else(|| id.clone(), |p| p.name.clone()),
        Group::Recent => crate::defined::UNASSIGNED.to_owned(),
    };
    let forest: Vec<_> = candidates
        .iter()
        .enumerate()
        .map(|(i, (_, title, route, target, lineage))| {
            let scope = target.scope.as_ref().expect("session scope");
            let matched = query.is_empty()
                || format!(
                    "{} {} {title} {route}",
                    label(&groups[i]),
                    scope.project.display()
                )
                .to_lowercase()
                .contains(&query);
            let parent = lineage
                .parent
                .as_ref()
                .filter(|p| p.host.is_none())
                .and_then(|p| {
                    p.scope
                        .as_ref()
                        .and_then(|scope| exact.get(&(scope, p.id.as_str())))
                        .or_else(|| {
                            if p.native_fallback {
                                by_runtime.get(&(p.runtime?, p.id.as_str()))?.as_ref()
                            } else if p.scope.is_none() {
                                by_project
                                    .get(&(&p.project, p.id.as_str(), p.runtime))?
                                    .as_ref()
                            } else {
                                None
                            }
                        })
                        .copied()
                });
            (i, parent, lineage.role().is_some(), matched)
        })
        .collect();
    let mut detached = Vec::new();
    for node in crate::session_forest::project(&forest) {
        if node.detached {
            detached.push(node);
        } else {
            projects
                .entry(groups[node.root].clone())
                .or_default()
                .push(node);
        }
    }
    let message = if projects.is_empty() && detached.is_empty() && !native {
        Some(if inv.scanning {
            "Loading sessions…"
        } else if inv.online {
            "No projects reported"
        } else {
            "No cached projects"
        })
    } else {
        None
    };
    let session_row = |node: crate::session_forest::Row, detached: bool| {
        let (_, title, route, target, lineage) = &candidates[node.index];
        let selected = current.is_some_and(|c| {
            target.thread.as_deref() == c.thread
                && target
                    .scope
                    .as_ref()
                    .is_some_and(|scope| c.project == scope.project && c.route == &scope.route)
        });
        let title = if selected {
            format!("● {title}")
        } else {
            title.clone()
        };
        let route = lineage.role().map_or_else(
            || route.clone(),
            |role| format!("{role} on {} · {route}", inv.display_name()),
        );
        TreeRow {
            host: id.clone(),
            registration: reg,
            tooltip: format!("{title} · {route}"),
            title,
            detail: route,
            action: Action::Session(target.clone()),
            status: None,
            policy: None,
            muted: !inv.online,
            enabled: inv.online,
            new_project: None,
            depth: node.depth.saturating_sub(usize::from(detached)),
            badge: None,
        }
    };
    let mut names = HashMap::new();
    for group in projects.keys() {
        *names.entry(label(group)).or_insert(0usize) += 1;
    }
    let single = projects.len() == 1;
    for (group, sessions) in projects {
        let name = label(&group);
        let project = match &group {
            Group::Project(id) => defined.and_then(|d| d.find(id)),
            _ => None,
        };
        let display = match (&group, project) {
            (Group::Folder(path), _) => path.display().to_string(),
            (_, Some(project)) => crate::defined::folders_label(project),
            _ => name.clone(),
        };
        let searched = format!("{name} {display}").to_lowercase();
        let project_matches = query.is_empty() || searched.contains(&query);
        if !project_matches && sessions.is_empty() {
            continue;
        }
        if group == Group::Recent && sessions.is_empty() {
            continue;
        }
        let current_group =
            current.is_some_and(|c| crate::defined::group(defined, c.project) == group);
        let open = expansion
            .projects
            .get(&(reg, group.clone()))
            .copied()
            .unwrap_or(single || !query.is_empty() || current_group);
        let (start_path, repository) = match (&group, project) {
            (Group::Folder(path), _) => (
                registered.get(path).map(|_| path.clone()),
                registered.get(path).copied().flatten(),
            ),
            (_, Some(project)) => (
                project.folders.first().cloned(),
                project.repository_id.as_deref(),
            ),
            _ => (None, None),
        };
        let shared = repository
            .and_then(|repo| repositories.get(repo))
            .filter(|hosts| hosts.len() > 1);
        let title = shared.map_or_else(
            || name.clone(),
            |hosts| {
                format!(
                    "{name} · {}",
                    hosts
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        );
        let new_project = start_path.filter(|_| inv.online).and_then(|path| {
            let last = current
                .and_then(|c| (c.project == path).then(|| c.route.clone()))
                .or_else(|| remembered.and_then(|h| h.project_route(&path)))
                .or_else(|| inv.recent.saved_route(&path));
            let route = crate::app::projects::available_route(
                &inv.directory.as_ref()?.routes,
                None,
                last.as_ref(),
            )?;
            Some(crate::app::projects::TreeStart {
                checkout: crate::workspace_state::Checkout {
                    host: id.clone(),
                    path,
                },
                registration: reg,
                host_name: inv.display_name().into(),
                repository: repository.map(str::to_owned),
                defined: project.map(|p| p.id.clone()),
                worktree: project.is_some_and(|p| {
                    p.new_session == Some(ox_desk_core::host_protocol::SessionStart::Worktree)
                }),
                route,
            })
        });
        output.push(TreeRow {
            host: id.clone(),
            registration: reg,
            title,
            detail: if names[&name] > 1 {
                display.clone()
            } else {
                format!(
                    "{} {}",
                    sessions.len(),
                    if sessions.len() == 1 {
                        "session"
                    } else {
                        "sessions"
                    }
                )
            },
            tooltip: display,
            action: Action::Project(group, open),
            status: None,
            policy: None,
            muted: !inv.online,
            enabled: true,
            new_project,
            depth: 0,
            badge: None,
        });
        if open {
            output.extend(sessions.into_iter().map(|node| session_row(node, false)));
        }
    }
    if !detached.is_empty() {
        output.push(TreeRow {
            host: id.clone(),
            registration: reg,
            title: "Workers without a visible lead".into(),
            detail: String::new(),
            tooltip: String::new(),
            action: Action::Detached,
            status: None,
            policy: None,
            muted: !inv.online,
            enabled: false,
            new_project: None,
            depth: 0,
            badge: None,
        });
        output.extend(detached.into_iter().map(|node| session_row(node, true)));
    }
    if let Some(message) = message {
        output.push(TreeRow {
            host: id.clone(),
            registration: reg,
            title: message.into(),
            detail: String::new(),
            tooltip: String::new(),
            action: Action::Message,
            status: None,
            policy: None,
            muted: !inv.online,
            enabled: false,
            new_project: None,
            depth: 0,
            badge: None,
        });
    }
    output
}

impl TreeRow {
    pub(crate) fn id(&self) -> String {
        let reg = self.registration;
        match &self.action {
            Action::Host(_) => format!("tree-host-{reg:?}"),
            Action::Project(Group::Folder(path), _) => {
                format!("tree-project-{reg:?}-{}", path.display())
            }
            // Every project-level row keeps the `tree-project-` prefix the window tests and
            // the keyboard cursor use; a folder path always starts with `/`.
            Action::Project(Group::Project(id), _) => {
                format!("tree-project-{reg:?}-defined:{id}")
            }
            Action::Project(Group::Recent, _) => format!("tree-project-{reg:?}-recent"),
            Action::Session(t) => format!("tree-thread-{reg:?}-{:?}-{:?}", t.scope, t.thread),
            Action::Message => format!("tree-empty-{reg:?}"),
            Action::Detached => format!("tree-detached-{reg:?}"),
            Action::Band if self.registration == overview::band() => "overview-needs-you".into(),
            Action::Band => format!("overview-host-{reg:?}"),
            Action::Workers(lead, _) => {
                format!(
                    "overview-workers-{reg:?}-{:?}-{:?}",
                    lead.scope, lead.thread
                )
            }
            Action::HostHome => format!("overview-home-{reg:?}"),
        }
    }
    /// A session row with its menu. Pinning, renaming and colours are kept by the
    /// session's own host view, so they are not offered here.
    fn session_menu(
        &self,
        target: Destination,
        from_overview: bool,
        owner: &WeakEntity<Workspace>,
        button: gpui_component::button::Button,
    ) -> AnyElement {
        use gpui_component::menu::ContextMenuExt as _;
        let (owner, title, online) = (owner.clone(), self.title.clone(), self.enabled);
        div()
            .id(SharedString::from(format!("menu-{}", self.id())))
            .flex_1()
            .min_w_0()
            .child(button)
            .context_menu(move |menu, _, _| {
                let (ws, open) = (owner.clone(), target.clone());
                let copy = |label: &'static str, text: Option<String>| {
                    kit::menu_item(label)
                        .disabled(text.is_none())
                        .on_click(move |_, _, cx| {
                            if let Some(text) = text.clone() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        })
                };
                menu.item(
                    kit::menu_item("Open")
                        .disabled(!online)
                        .on_click(move |_, w, cx| {
                            let _ = ws.update(cx, |s, cx| {
                                if from_overview {
                                    s.open_overview_row(&open, w, cx);
                                } else {
                                    s.open_destination(&open, w, cx);
                                }
                            });
                        }),
                )
                .separator()
                .item(copy("Copy thread ID", target.thread.clone()))
                .item(copy(
                    "Copy project path",
                    target
                        .scope
                        .as_ref()
                        .map(|scope| scope.project.display().to_string()),
                ))
                .item(copy("Copy thread title", Some(title.clone())))
            })
            .into_any_element()
    }
    pub(crate) fn render(
        &self,
        owner: &WeakEntity<Workspace>,
        width: Pixels,
        p: Palette,
        nav: &Keyboard,
        index: usize,
        current: Option<&str>,
    ) -> AnyElement {
        let reg = self.registration;
        let host = self.host.clone();
        let ws = owner.clone();
        let (indent, arrow) = match &self.action {
            Action::Host(open) => (0., Some(*open)),
            Action::Project(_, open) => (8., Some(*open)),
            Action::Band => (0., None),
            // Overview rows share the reading edge of the Home rows.
            Action::Workers(_, open) => (4. + 12. * self.depth.min(8) as f32, Some(*open)),
            Action::HostHome => (4., None),
            Action::Session(_) if self.badge.is_some() => {
                (4. + 12. * self.depth.min(8) as f32, None)
            }
            _ => (19. + 10. * self.depth.min(8) as f32, None),
        };
        // Overview sessions read at the size of the Home rows.
        let title_size = if self.badge.is_some() {
            Step::Ui
        } else {
            Step::Meta
        };
        let id = self.id();
        let action = self.action.clone();
        let from_overview = nav.overview;
        let mut line = kit::row().w_full().min_w_0().gap_1().pl(px(indent));
        if matches!(self.action, Action::Band) {
            // The same keyline as the navigator's section headings.
            line = line
                .gap(px(kit::SPACE_S))
                .child(div().flex_shrink_0().w(px(10.)).h(px(2.)).bg(rgb(p.accent)))
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(width * 0.7)
                        .truncate()
                        .text_size(p.text(Step::Meta))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.muted))
                        .child(self.title.to_uppercase()),
                )
                .child(div().min_w_0().flex_1().h(px(1.)).bg(rgb(p.line)))
                .when_some(self.badge.clone(), |line, (badge, color)| {
                    line.child(
                        div()
                            .flex_shrink_0()
                            .text_size(p.text(Step::Label))
                            .text_color(rgb(color))
                            .child(badge),
                    )
                });
        } else if let Some(open) = arrow {
            line = line.child(div().text_size(p.text(Step::Label)).child(if open {
                "▾"
            } else {
                "▸"
            }));
        }
        if let Some(color) = self.status {
            line = line.child(
                div()
                    .size(px(6.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(color)),
            );
        }
        if !matches!(self.action, Action::Band) {
            line = line.child(
                kit::col()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .truncate()
                            .text_size(p.text(title_size))
                            .line_height(p.text(title_size))
                            .text_color(rgb(if self.muted { p.muted } else { p.fg }))
                            .child(self.title.clone()),
                    )
                    .when(!self.detail.is_empty(), |col| {
                        col.child(
                            div()
                                .truncate()
                                .text_size(p.text(Step::Label))
                                .text_color(rgb(p.muted))
                                .child(self.detail.clone()),
                        )
                    }),
            );
            if let Some((badge, color)) = self.badge.clone() {
                line = line.child(
                    div()
                        .flex_shrink_0()
                        .text_size(p.text(Step::Label))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(color))
                        .child(badge),
                );
            }
        }
        if let Some(policy) = self.policy {
            line = line.child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .bg(rgb(p.raised))
                    .text_color(rgb(p.fg))
                    .text_size(p.text(Step::Label))
                    .child(policy),
            );
        }
        let name = match &self.action {
            Action::Host(open) | Action::Project(_, open) => format!(
                "{} · {} · {}",
                self.title,
                if *open { "expanded" } else { "collapsed" },
                self.tooltip
            ),
            Action::Workers(_, open) => format!(
                "{} · {}",
                self.title,
                if *open { "expanded" } else { "collapsed" }
            ),
            Action::Session(_) if !self.enabled => format!("{} · Offline", self.tooltip),
            _ => self.tooltip.clone(),
        };
        let focused = current == Some(id.as_str());

        let keys = nav.clone();
        let clicked = owner.clone();
        let disclosure = arrow.is_some();
        let button = kit::nav_row(
            id.clone(),
            name.clone(),
            kit::ROW_HEIGHT,
            self.enabled,
            move |_, w, cx| {
                let _ = ws.update(cx, |s, cx| {
                    match &action {
                        Action::Band => return,
                        Action::Workers(lead, open) => {
                            if *open {
                                s.overview_open.remove(lead);
                            } else {
                                s.overview_open.insert(lead.clone());
                            }
                            s.fleet_changed(cx);
                            return;
                        }
                        Action::HostHome => {
                            s.show_host_home(&host, reg, w, cx);
                            return;
                        }
                        _ => {}
                    }
                    let Some(entry) = s
                        .inventory
                        .get(&host)
                        .filter(|e| e.entity_id() == reg)
                        .cloned()
                    else {
                        return;
                    };
                    match &action {
                        Action::Host(open) => {
                            s.tree.hosts.insert(reg, !open);
                            if !open {
                                entry.update(cx, |inv, cx| inv.load_saved(cx));
                            }
                        }
                        Action::Project(group, open) => {
                            s.tree.projects.insert((reg, group.clone()), !*open);
                        }
                        Action::Session(target) if from_overview => {
                            s.open_overview_row(target, w, cx);
                            return;
                        }
                        Action::Session(target) => {
                            s.open_destination(target, w, cx);
                            return;
                        }
                        Action::Message
                        | Action::Detached
                        | Action::Band
                        | Action::Workers(..)
                        | Action::HostHome => return,
                    }
                    s.fleet_changed(cx);
                });
                if disclosure {
                    keys.select(index, &clicked, w, cx);
                }
            },
        )
        .tooltip(name)
        .when(focused && self.enabled, |button| {
            button.track_focus(&nav.focus)
        })
        .child(line);
        let mut row = kit::row()
            .w(width)
            .h(px(kit::ROW_HEIGHT))
            .px(px(kit::GUTTER))
            .child(match &self.action {
                Action::Session(target) => {
                    self.session_menu(target.clone(), from_overview, owner, button)
                }
                _ => div().flex_1().min_w_0().child(button).into_any_element(),
            });
        if let Some(start) = self.new_project.clone() {
            let ws = owner.clone();
            row = row.child(kit::icon_button(
                p,
                format!("{id}-new"),
                "+",
                format!(
                    "New {} on {} · {} · {}",
                    if start.worktree {
                        "worktree session"
                    } else {
                        "session"
                    },
                    start.host_name,
                    start.checkout.path.display(),
                    start.route.label()
                ),
                move |_, w, cx| {
                    let _ = ws.update(cx, |s, cx| s.start_tree_project(&start, w, cx));
                },
            ));
        }
        let keys = nav.clone();
        let owner = owner.clone();
        row.when(focused && !self.enabled, |row| {
            row.track_focus(&nav.focus).bg(rgb(p.hover))
        })
        .on_key_down(move |event: &KeyDownEvent, w, cx| {
            if event.keystroke.modifiers != Modifiers::default() {
                return;
            }
            let Some(next) = keys.next(index, &event.keystroke.key) else {
                if matches!(event.keystroke.key.as_str(), "down" | "j")
                    && index + 1 == keys.ids.len()
                    && let Some(focus) = &keys.native_focus
                {
                    keys.scroll
                        .scroll_to_item(keys.ids.len(), ScrollStrategy::Nearest);
                    focus.focus(w, cx);
                }
                if event.keystroke.key == "/"
                    && let Some(filter) = &keys.filter
                {
                    filter.focus(w, cx);
                }
                if matches!(
                    event.keystroke.key.as_str(),
                    "up" | "down" | "j" | "k" | "end" | "p" | "u" | "c" | "r" | "f2" | "/"
                ) {
                    cx.stop_propagation();
                }
                return;
            };
            keys.select(next, &owner, w, cx);
            w.prevent_default();
            cx.stop_propagation();
        })
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn the_host_tree_follows_a_saved_order_and_keeps_the_active_host_last() {
        let ids = [
            None,
            Some("studio".to_owned()),
            Some("laptop".to_owned()),
            Some("nas".to_owned()),
        ];
        use ox_desk_core::overview::choices::Choices;
        let names = |active: &Option<String>, choices: &Choices| -> Vec<Option<String>> {
            tree_order(
                ids.iter().map(|id| (id, ())).collect(),
                |_| String::new(),
                active,
                choices,
            )
            .into_iter()
            .map(|(id, _)| id.clone())
            .collect()
        };
        let mut choices = Choices::default();
        // Today: this computer first, then by name (all equal here, so by id),
        // with the active host last.
        let studio = Some("studio".to_owned());
        assert_eq!(
            names(&studio, &choices),
            [None, ids[2].clone(), ids[3].clone(), studio.clone()]
        );
        choices.order = vec!["nas".into(), "local".into(), "studio".into()];
        assert_eq!(
            names(&None, &choices),
            [ids[3].clone(), studio.clone(), ids[2].clone(), None]
        );
        assert_eq!(
            names(&studio, &choices),
            [ids[3].clone(), None, ids[2].clone(), studio]
        );
    }

    #[::core::prelude::v1::test]
    fn next_and_previous_walk_the_sessions_of_every_host() {
        let row = |thread: Option<&str>, enabled| TreeRow {
            host: None,
            registration: 7u64.into(),
            title: String::new(),
            detail: String::new(),
            tooltip: String::new(),
            action: thread.map_or(Action::Band, |id| {
                Action::Session(Destination {
                    host: None,
                    registration: 7u64.into(),
                    scope: None,
                    thread: Some(id.into()),
                })
            }),
            status: None,
            policy: None,
            muted: false,
            enabled,
            new_project: None,
            depth: 0,
            badge: None,
        };
        let tree = Tree {
            rows: vec![
                row(None, true),
                row(Some("a"), true),
                row(Some("offline"), false),
                row(None, true),
                row(Some("b"), true),
            ],
            ..Default::default()
        };
        let step = |shown: &str, forward| {
            tree.step(|t| t.thread.as_deref() == Some(shown), forward)
                .map(|(index, target)| (index, target.thread.unwrap()))
        };
        assert_eq!(step("a", true), Some((4, "b".into())));
        assert_eq!(step("b", false), Some((1, "a".into())));
        assert_eq!(step("b", true), None);
        assert_eq!(step("elsewhere", true), Some((1, "a".into())));
        assert_eq!(step("elsewhere", false), Some((4, "b".into())));
    }

    #[::core::prelude::v1::test]
    fn every_project_level_row_keeps_the_tree_project_prefix() {
        let reg: EntityId = 7u64.into();
        let row = |action| TreeRow {
            host: None,
            registration: reg,
            title: String::new(),
            detail: String::new(),
            tooltip: String::new(),
            action,
            status: None,
            policy: None,
            muted: false,
            enabled: true,
            new_project: None,
            depth: 0,
            badge: None,
        };
        let ids: Vec<_> = [
            Group::Folder("/w/ox".into()),
            Group::Project("p1".into()),
            Group::Recent,
        ]
        .into_iter()
        .map(|g| row(Action::Project(g, false)).id())
        .collect();
        assert!(
            ids.iter().all(|id| id.starts_with("tree-project-")),
            "{ids:?}"
        );
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 3);
    }
}

#[derive(Clone)]
pub(crate) struct Keyboard {
    ids: std::rc::Rc<Vec<String>>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    native_focus: Option<FocusHandle>,
    /// The search field `/` focuses from a row, when the rows have one.
    pub(crate) filter: Option<FocusHandle>,
    /// The rows are the All hosts overview's.
    pub(crate) overview: bool,
}
impl Keyboard {
    pub(crate) fn new(
        rows: &[TreeRow],
        scroll: UniformListScrollHandle,
        focus: FocusHandle,
        native_focus: Option<FocusHandle>,
    ) -> Self {
        Self {
            ids: std::rc::Rc::new(rows.iter().map(TreeRow::id).collect()),
            scroll,
            focus,
            native_focus,
            filter: None,
            overview: false,
        }
    }
    fn next(&self, index: usize, key: &str) -> Option<usize> {
        match key {
            "home" => Some(0),
            "end" if self.native_focus.is_none() => self.ids.len().checked_sub(1),
            "up" | "k" => index.checked_sub(1),
            "down" | "j" if index + 1 < self.ids.len() => Some(index + 1),
            _ => None,
        }
    }
    pub(crate) fn recover(
        &self,
        cursor: Option<&str>,
        owner: WeakEntity<Workspace>,
        fallback: Option<FocusHandle>,
        w: &mut Window,
    ) {
        let Some(cursor) = cursor
            .filter(|id| self.focus.is_focused(w) && !self.ids.iter().any(|key| key == *id))
            .map(str::to_owned)
        else {
            return;
        };
        let keys = self.clone();
        w.on_next_frame(move |w, cx| {
            if !owner
                .upgrade()
                .is_some_and(|ws| ws.read(cx).tree_cursor.as_ref() == Some(&cursor))
            {
                return;
            }
            if keys.ids.is_empty() {
                let _ = owner.update(cx, |s, _| s.tree_cursor = None);
                if let Some(focus) = fallback {
                    focus.focus(w, cx);
                }
            } else {
                keys.select(0, &owner, w, cx);
            }
        });
    }

    pub(crate) fn select(
        &self,
        index: usize,
        ws: &WeakEntity<Workspace>,
        w: &mut Window,
        cx: &mut App,
    ) {
        let Some(id) = self.ids.get(index) else {
            return;
        };
        let _ = ws.update(cx, |s, cx| {
            s.tree_cursor = Some(id.clone());
            if let Some(view) = s.visible_host() {
                gpui::App::notify(cx, view.entity_id());
            }
            cx.notify();
        });
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        let focus = self.focus.clone();
        w.on_next_frame(move |w, cx| focus.focus(w, cx));
    }
}

pub(crate) struct Tree {
    pub keyboard: Option<Keyboard>,
    pub palette: Option<Palette>,
    pub revision: u64,
    pub filter: String,
    pub rows: Vec<TreeRow>,
    pub native: bool,
    /// The rows are the All hosts overview.
    pub overview: bool,
}
impl Tree {
    /// The session before or after the shown one, in the order of the rows. With
    /// none of them shown, the first or the last.
    pub(crate) fn step(
        &self,
        shown: impl Fn(&Destination) -> bool,
        forward: bool,
    ) -> Option<(usize, Destination)> {
        let sessions: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.enabled)
            .filter_map(|(index, row)| match &row.action {
                Action::Session(target) => Some((index, target)),
                _ => None,
            })
            .collect();
        let current = sessions.iter().position(|(_, target)| shown(target));
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => sessions.len().checked_sub(1)?,
            (Some(at), true) => at + 1,
            (Some(at), false) => at.checked_sub(1)?,
        };
        sessions
            .get(next)
            .map(|(index, target)| (*index, (*target).clone()))
    }
}
impl Default for Tree {
    fn default() -> Self {
        Self {
            keyboard: None,
            palette: None,
            revision: u64::MAX,
            filter: String::new(),
            rows: Vec::new(),
            native: true,
            overview: false,
        }
    }
}
