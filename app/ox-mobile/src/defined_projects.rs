//! The phone's view of the projects defined on its paired host.
//!
//! The host owns every definition: this module only orders them, works out which
//! project a session belongs to (`ox_desk_core::projects::owner`), and builds the
//! `ProjectEdit` requests the phone sends. Nothing here is drawn, so all of it is
//! tested on the build machine.
use crate::session_tree::{self, FoldState, ParentLookup, TreeInput, TreeRow};
use ox_desk_core::{
    desktop_behavior::WorkerApprovals,
    host_protocol::{
        CREATE_FOLDER, NEW_THREAD_ROUTE, PROJECT_WORKER_RULES, PROJECTS, PROJECTS_REPAIR, Project,
        ProjectEdit, ProjectPlacement, ProjectResults, ProjectWorkers, SCRATCH, Scope, WORKTREES,
    },
    modes::Level,
    projects,
    runtime::Route,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

/// How many unassigned recent sessions the Projects screen shows before "Show more".
pub(crate) const RECENT_PAGE: usize = 8;

/// The live state of a project, or of one folder, across all its sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    NeedsApproval,
    Live,
    Idle,
}

impl Status {
    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::NeedsApproval => 2,
            Self::Live => 1,
            Self::Idle => 0,
        }
    }

    /// The more urgent of two states: an approval outranks a running turn.
    pub(crate) fn max(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// The state of one session: the host's signed row status and whether the host
/// lists it as waiting for an approval, read as the live catalog reads them.
pub(crate) fn session_status(status: &str, waiting: bool) -> Status {
    if waiting {
        Status::NeedsApproval
    } else if crate::catalog_rows::Filter::Running.keeps(status, false) {
        Status::Live
    } else {
        Status::Idle
    }
}

/// What the paired host offers for defined projects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Support {
    /// The host stores projects and accepts `EditProject`. Without it the phone
    /// lists folders exactly as it did before projects existed.
    pub projects: bool,
    /// The host applies `ProjectWorkers`, so the worker rules editor is shown.
    pub worker_rules: bool,
    pub read_worker_commands: bool,
    /// The host makes scratch folders for project-less threads (`SCRATCH`).
    /// Without it the phone offers no "New thread" action.
    pub scratch: bool,
    /// The host reports an unreadable projects file and can repair it.
    pub repair: bool,
    /// The host stores a default route for new threads. Without it Settings
    /// shows no default and New thread uses the last route, as before.
    pub new_thread_route: bool,
    /// The host makes Git worktrees for sessions (`WORKTREES`) and stores where a
    /// project's new sessions start.
    pub worktrees: bool,
    /// The host makes one new folder inside the folder being browsed
    /// (`CREATE_FOLDER`). Without it the folder browser offers no "New folder".
    pub create_folder: bool,
}

pub(crate) fn support(capabilities: &[String]) -> Support {
    let has = |name: &str| capabilities.iter().any(|cap| cap == name);
    Support {
        projects: has(PROJECTS),
        worker_rules: has(PROJECTS) && has(PROJECT_WORKER_RULES),
        read_worker_commands: has(PROJECTS)
            && has(PROJECT_WORKER_RULES)
            && has(ox_desk_core::host_protocol::PROJECT_READ_WORKER_COMMANDS),
        scratch: has(SCRATCH),
        repair: has(PROJECTS) && has(PROJECTS_REPAIR),
        new_thread_route: has(PROJECTS) && has(NEW_THREAD_ROUTE),
        worktrees: has(PROJECTS) && has(WORKTREES),
        create_folder: has(CREATE_FOLDER),
    }
}

/// The Projects screen's two lists.
pub(crate) struct Sections<'a> {
    /// Most recently pinned first.
    pub pinned: Vec<&'a Project>,
    /// By name, ignoring case.
    pub others: Vec<&'a Project>,
}

fn by_name(a: &Project, b: &Project) -> std::cmp::Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.id.cmp(&b.id))
}

pub(crate) fn sections(projects: &[Project]) -> Sections<'_> {
    let (mut pinned, mut others): (Vec<_>, Vec<_>) =
        projects.iter().partition(|p| p.pinned_at.is_some());
    pinned.sort_by(|a, b| b.pinned_at.cmp(&a.pinned_at).then_with(|| by_name(a, b)));
    others.sort_by(|a, b| by_name(a, b));
    Sections { pinned, others }
}

/// A path shortened to its last two components, for a quiet subtitle.
pub(crate) fn compact_path(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy()),
            _ => None,
        })
        .collect();
    match parts.len() {
        0 => path.display().to_string(),
        1..=2 => parts.join("/"),
        len => format!("…/{}/{}", parts[len - 2], parts[len - 1]),
    }
}

/// The repository when one is set, else the first folder, and how many folders
/// the project has when it has more than one.
pub(crate) fn subtitle(project: &Project) -> String {
    let base = project
        .repository
        .clone()
        .filter(|r| !r.trim().is_empty())
        .or_else(|| project.folders.first().map(|f| compact_path(f)))
        .unwrap_or_default();
    match project.folders.len() {
        0 | 1 => base,
        n => format!("{base} · {n} folders"),
    }
}

/// How many of `total` recent threads Home shows after "Show more" asked for
/// `requested`: at least the first page, never more than there are.
pub(crate) fn recent_shown(total: usize, requested: usize) -> usize {
    RECENT_PAGE.max(requested).min(total)
}

/// The state of `project`: the most urgent state of every scope whose folder it
/// owns. A scope in a nested project's folder counts for that project only.
pub(crate) fn status<'a>(
    projects: &[Project],
    project: &str,
    scopes: impl IntoIterator<Item = (&'a Path, Status)>,
) -> Status {
    scopes
        .into_iter()
        .filter(|(folder, _)| projects::owner(projects, folder).is_some_and(|p| p.id == project))
        .fold(Status::Idle, |worst, (_, status)| worst.max(status))
}

/// The name of the project a session in `cwd` belongs to.
pub(crate) fn owner_name<'a>(projects: &'a [Project], cwd: &Path) -> Option<&'a str> {
    projects::owner(projects, cwd).map(|p| p.name.as_str())
}

/// One recent session, from the live catalog or the host's session history.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Recent {
    pub scope: Scope,
    pub id: String,
    pub title: String,
    pub updated_at: i64,
    pub status: Status,
    /// The row comes from the live catalog, which takes precedence over history.
    pub live: bool,
    pub role: crate::session_tree::Role,
    pub parent_hint: Option<String>,
    pub parent: Option<ParentLookup>,
    pub handoff: bool,
}

/// The same all-words search used in Activity, including every checkout a project owns.
pub(crate) fn project_matches(needle: &str, project: &Project) -> bool {
    use std::borrow::Cow;
    crate::catalog_rows::activity_matches(
        needle,
        std::iter::once(Cow::Borrowed(project.name.as_str()))
            .chain(project.repository.as_deref().map(Cow::Borrowed))
            .chain(
                project
                    .folders
                    .iter()
                    .map(|folder| folder.to_string_lossy()),
            ),
    )
}

/// Signed launch origins, native parent IDs and legacy worker flags can reach
/// a client in different updates. Use the most specific evidence for this ID.
pub(crate) fn lineage_priority(
    role: session_tree::Role,
    parent: Option<&ParentLookup>,
    handoff: bool,
) -> (u8, bool) {
    let priority = if handoff {
        4
    } else if matches!(role, session_tree::Role::Worker { job_id: Some(_) }) {
        3
    } else if parent.is_some() {
        2
    } else {
        u8::from(role.is_subordinate())
    };
    (priority, parent.is_some())
}

impl Recent {
    fn inherit_lineage(&mut self, other: Self) {
        if lineage_priority(other.role, other.parent.as_ref(), other.handoff)
            > lineage_priority(self.role, self.parent.as_ref(), self.handoff)
        {
            self.handoff = other.handoff;
            self.role = other.role;
            self.parent = other.parent;
            self.parent_hint = other.parent_hint;
        } else if self.parent_hint.is_none()
            && self.parent == other.parent
            && self.role == other.role
        {
            self.parent_hint = other.parent_hint;
        }
    }

    pub(crate) fn matches(&self, needle: &str, projects: &[Project]) -> bool {
        if needle.is_empty() {
            return true;
        }
        let project = projects::owner(projects, &self.scope.project);
        crate::catalog_rows::activity_matches(
            needle,
            [
                self.title.as_str(),
                self.id.as_str(),
                &self.scope.project.to_string_lossy(),
                project.map_or("", |p| p.name.as_str()),
                project.and_then(|p| p.repository.as_deref()).unwrap_or(""),
                &self.scope.route.label(),
                self.scope.route.runtime.name(),
            ],
        )
    }
}

/// Order threads by recency, preferring live catalog state over disk history.
pub(crate) fn recent_activity(rows: impl IntoIterator<Item = Recent>) -> Vec<Recent> {
    let mut kept: HashMap<(Scope, String), Recent> = HashMap::new();
    for row in rows {
        let key = (row.scope.clone(), row.id.clone());
        match kept.entry(key) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(row);
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let current = entry.get_mut();
                let mut other = row;
                if (other.live, other.updated_at) > (current.live, current.updated_at) {
                    std::mem::swap(current, &mut other);
                }
                current.inherit_lineage(other);
            }
        }
    }
    let mut rows: Vec<_> = kept.into_values().collect();
    rows.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

pub(crate) enum RecentRow {
    Section(&'static str, usize),
    Thread(TreeRow<usize>),
    OtherWorkers { count: usize, waiting: usize },
}

impl RecentRow {
    pub(crate) fn starts_family(&self) -> bool {
        match self {
            Self::OtherWorkers { .. } => true,
            Self::Thread(node) => node.depth == 0 && !node.role.is_subordinate(),
            Self::Section(..) => false,
        }
    }
}

/// Project ownership and urgency belong to the whole conversation. Searching a
/// child's title retains its ancestors, including a lead in another checkout.
pub(crate) fn recent_rows(
    activity: &[Recent],
    projects: &[Project],
    project: Option<&str>,
    query: &str,
    fold: &FoldState,
    show_other_workers: bool,
) -> Vec<RecentRow> {
    let query = query.trim();
    let inputs = activity
        .iter()
        .enumerate()
        .map(|(index, thread)| TreeInput {
            key: (thread.scope.clone(), thread.id.clone()),
            item: index,
            title: thread.title.clone(),
            role: thread.role,
            parent: thread.parent.clone(),
            updated_at: thread.updated_at,
            running: thread.status == Status::Live,
            waiting: thread.status == Status::NeedsApproval,
            matched: thread.matches(query, projects),
        })
        .collect();
    let (tree, _) = session_tree::build_tree(
        inputs,
        crate::catalog_rows::Sort::Recent,
        !query.is_empty(),
        fold,
    );
    let mut groups = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut roots = [0; 4];
    let mut detached_waiting = 0;
    let mut group = 0;
    let mut include = true;
    for node in tree {
        if node.depth == 0 {
            let thread = &activity[node.item];
            include = project.is_none_or(|id| {
                projects::owner(projects, &thread.scope.project).is_some_and(|owner| owner.id == id)
            });
            group = if node.role.is_subordinate() {
                3
            } else if thread.status == Status::NeedsApproval || node.rollup.waiting > 0 {
                0
            } else if thread.status == Status::Live || node.rollup.running > 0 {
                1
            } else {
                2
            };
            if include {
                roots[group] += if group == 3 {
                    detached_waiting +=
                        usize::from(thread.status == Status::NeedsApproval) + node.rollup.waiting;
                    1 + node.rollup.descendants
                } else {
                    1
                };
            }
        }
        if include {
            groups[group].push(node);
        }
    }
    let mut rows = Vec::new();
    let [waiting, live, recent, others] = groups;
    let mut other_rows = Vec::new();
    if !others.is_empty() {
        other_rows.push(RecentRow::OtherWorkers {
            count: roots[3],
            waiting: detached_waiting,
        });
        if show_other_workers || !query.is_empty() {
            other_rows.extend(others.into_iter().map(RecentRow::Thread));
        }
    }
    if detached_waiting > 0 {
        rows.append(&mut other_rows);
    }
    for ((label, group), count) in [("NEEDS YOU", waiting), ("LIVE", live), ("RECENT", recent)]
        .into_iter()
        .zip(roots)
    {
        if project.is_some() && count > 0 {
            rows.push(RecentRow::Section(label, count));
        }
        rows.extend(group.into_iter().map(RecentRow::Thread));
    }
    rows.append(&mut other_rows);
    rows
}

/// The lead rows that come first for a folder no project owns, where Home
/// offers to put that folder in one.
pub(crate) fn unowned_folder_rows<'a>(
    rows: &'a [RecentRow],
    activity: &'a [Recent],
    projects: &'a [Project],
) -> impl Iterator<Item = usize> + 'a {
    let mut seen = std::collections::HashSet::new();
    rows.iter().enumerate().filter_map(move |(index, row)| {
        let RecentRow::Thread(node) = row else {
            return None;
        };
        let folder = activity[node.item].scope.project.as_path();
        (!node.role.is_subordinate()
            && projects::owner(projects, folder).is_none()
            && seen.insert(folder))
        .then_some(index)
    })
}

fn update(project: &str) -> ProjectEdit {
    ProjectEdit::Update {
        project: project.to_owned(),
        name: None,
        repository: None,
        folders: None,
        workers: None,
        new_session: None,
    }
}

/// Where a project's new sessions start. The project screens that call this are
/// compiled only for the phone targets, so Linux test builds see it as unused.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn set_new_session(
    project: &str,
    start: ox_desk_core::host_protocol::SessionStart,
) -> ProjectEdit {
    ProjectEdit::Update {
        project: project.to_owned(),
        name: None,
        repository: None,
        folders: None,
        workers: None,
        new_session: Some(start),
    }
}

/// Trim an optional name for `Client::NewWorktree` (`ox/<name>`) and let the host normalize it.
pub(crate) fn normalize_worktree_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn repository(text: &str) -> Option<String> {
    Some(text.trim().to_owned()).filter(|r| !r.is_empty())
}

/// A new project. The host reads the first folder's `origin` when no repository
/// is given, and normalises one that is.
pub(crate) fn create(
    name: &str,
    repository_text: &str,
    folders: Vec<PathBuf>,
) -> Result<ProjectEdit, String> {
    let name = projects::name(name)?;
    let folders = projects::dedup_folders(folders);
    if folders.is_empty() {
        return Err("Add a folder on this host to the project.".into());
    }
    Ok(ProjectEdit::Create {
        name,
        repository: repository(repository_text),
        folders,
    })
}

/// A project made from one folder, named after it.
pub(crate) fn create_from_folder(folder: &Path) -> ProjectEdit {
    ProjectEdit::Create {
        name: projects::folder_name(folder),
        repository: None,
        folders: vec![folder.to_path_buf()],
    }
}

pub(crate) fn rename(project: &str, name: &str) -> Result<ProjectEdit, String> {
    let mut edit = update(project);
    if let ProjectEdit::Update { name: n, .. } = &mut edit {
        *n = Some(projects::name(name)?);
    }
    Ok(edit)
}

/// A rename, only when the typed name differs from the one the form opened
/// with. Saving an untouched field would put back a name another device has
/// changed since.
pub(crate) fn rename_if_changed(
    project: &str,
    opened: &str,
    typed: &str,
) -> Option<Result<ProjectEdit, String>> {
    (typed.trim() != opened.trim()).then(|| rename(project, typed))
}

/// A repository change, only when the typed value differs from the one the
/// form opened with (blank clears it).
pub(crate) fn repository_if_changed(
    project: &str,
    opened: Option<&str>,
    typed: &str,
) -> Option<ProjectEdit> {
    (repository(typed).as_deref() != opened.map(str::trim).filter(|r| !r.is_empty()))
        .then(|| set_repository(project, typed))
}

/// Sets the repository, or clears it when `text` is blank.
pub(crate) fn set_repository(project: &str, text: &str) -> ProjectEdit {
    let mut edit = update(project);
    if let ProjectEdit::Update { repository: r, .. } = &mut edit {
        *r = Some(repository(text));
    }
    edit
}

fn with_folders(project: &str, folders: Vec<PathBuf>) -> ProjectEdit {
    let mut edit = update(project);
    if let ProjectEdit::Update { folders: f, .. } = &mut edit {
        *f = Some(folders);
    }
    edit
}

/// Adds `folder` to the project's folders as the host last reported them. Built
/// when the person taps, from the phone's freshest copy, so after a refusal and
/// refresh a second tap adds to whatever other devices saved meanwhile.
pub(crate) fn add_folder(project: &Project, folder: &Path) -> Result<ProjectEdit, String> {
    if project.folders.iter().any(|f| f == folder) {
        return Err(format!(
            "{} is already in {}.",
            folder.display(),
            project.name
        ));
    }
    let mut folders = project.folders.clone();
    folders.push(folder.to_path_buf());
    Ok(with_folders(&project.id, folders))
}

/// Removes `folder` from the project's folders as the host last reported them.
/// `None` when the folder is already gone, such as when another device removed
/// it: there is nothing left to do, and that is not an error.
pub(crate) fn remove_folder(
    project: &Project,
    folder: &Path,
) -> Result<Option<ProjectEdit>, String> {
    let folders: Vec<_> = project
        .folders
        .iter()
        .filter(|f| f.as_path() != folder)
        .cloned()
        .collect();
    if folders.len() == project.folders.len() {
        return Ok(None);
    }
    if folders.is_empty() {
        return Err(
            "A project needs at least one folder. Add another first, or delete the project.".into(),
        );
    }
    Ok(Some(with_folders(&project.id, folders)))
}

pub(crate) fn pin(project: &Project, pinned: bool) -> ProjectEdit {
    ProjectEdit::Pin {
        project: project.id.clone(),
        pinned,
    }
}

pub(crate) fn delete(project: &Project) -> ProjectEdit {
    ProjectEdit::Delete {
        project: project.id.clone(),
    }
}

/// Ask the host to make an unreadable projects file usable again.
pub(crate) fn repair() -> ProjectEdit {
    ProjectEdit::Repair {}
}

pub(crate) fn save_workers(project: &str, workers: ProjectWorkers) -> ProjectEdit {
    let mut edit = update(project);
    if let ProjectEdit::Update { workers: w, .. } = &mut edit {
        *w = Some(workers);
    }
    edit
}

/// Whether the host could read its projects file, and what the last repair
/// reported. Home shows the error until a listing comes back without one, and
/// the repair notes until the person dismisses them, so a dropped rule is
/// never silent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileHealth {
    /// The host's sentence when it cannot read the file.
    pub error: Option<String>,
    /// An unreadable-file sentence the person already dismissed, hidden until a
    /// different error arrives.
    pub dismissed_error: Option<String>,
    /// What the last repair kept, dropped and where it put the backup copy.
    pub notes: Vec<String>,
}

impl FileHealth {
    /// A project listing arrived. A later listing never hides repair notes.
    pub(crate) fn listed(&mut self, error: Option<String>) {
        self.error = error.filter(|e| !e.trim().is_empty());
        if self.error.as_deref() != self.dismissed_error.as_deref() {
            self.dismissed_error = None;
        }
    }

    pub(crate) fn shown_error(&self) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|error| self.dismissed_error.as_deref() != Some(*error))
    }

    /// The host repaired the file and said what it did.
    pub(crate) fn repaired(&mut self, notes: Vec<String>) {
        self.error = None;
        self.dismissed_error = None;
        self.notes = notes;
    }

    pub(crate) fn dismiss(&mut self) {
        self.notes.clear();
    }

    pub(crate) fn dismiss_error(&mut self) {
        self.dismissed_error = self.error.clone();
    }
}

/// Whether a listing or edit reply at revision `incoming` is at least as new as
/// the revision the phone holds. An older one is dropped, so a slow reply never
/// replaces what a later edit saved. A host that reports no revision is taken as
/// it comes.
pub(crate) fn is_current(held: Option<u64>, incoming: Option<u64>) -> bool {
    match (held, incoming) {
        (Some(held), Some(incoming)) => incoming >= held,
        _ => true,
    }
}

/// The distinct routes the host offers that can run workers.
pub(crate) fn worker_routes(routes: &[Route]) -> Vec<Route> {
    let mut out: Vec<Route> = Vec::new();
    for route in routes {
        if route.runtime.supports_workers() && !out.contains(route) {
            out.push(route.clone());
        }
    }
    out
}

/// The worker rules form. Text fields hold what was typed; an empty field is "not
/// set". Choice fields use `None` for "not set", which is distinct from any value.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RulesDraft {
    pub placement_default: String,
    pub placement_os: String,
    pub background_placement: String,
    /// Named placement rules as (name, selector), in the order shown.
    pub named: Vec<(String, String)>,
    pub results: Option<ProjectResults>,
    pub result_max_age_days: String,
    pub default_route: Option<Route>,
    pub default_max_minutes: String,
    pub allowed_routes: Option<Vec<Route>>,
    pub max_permission: Option<Level>,
    pub max_per_parent: String,
    pub approvals: Option<WorkerApprovals>,
    pub parent_read_commands: Option<bool>,
    pub yolo_grant: Option<bool>,
}

fn number(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Named placement rules as typed, skipping blank rows.
fn named_rules(rows: &[(String, String)]) -> Result<BTreeMap<String, String>, String> {
    let mut named = BTreeMap::new();
    for (name, selector) in rows {
        let (name, selector) = (name.trim(), selector.trim());
        if name.is_empty() && selector.is_empty() {
            continue;
        }
        if name.is_empty() || selector.is_empty() {
            return Err("A placement rule needs both a name and a host selector.".into());
        }
        if named.insert(name.to_owned(), selector.to_owned()).is_some() {
            return Err(format!("There are two placement rules called {name}."));
        }
    }
    Ok(named)
}

fn parse_number(text: &str, what: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u32>()
        .map(Some)
        .map_err(|_| format!("{what} must be a whole number, or empty for not set."))
}

impl RulesDraft {
    pub(crate) fn from_workers(workers: Option<&ProjectWorkers>) -> Self {
        let Some(w) = workers else {
            return Self::default();
        };
        let placement = w.placement.clone().unwrap_or_default();
        Self {
            placement_default: placement.default.unwrap_or_default(),
            placement_os: placement.os.unwrap_or_default(),
            background_placement: w.background_placement.clone().unwrap_or_default(),
            named: placement.named.into_iter().collect(),
            results: w.results,
            result_max_age_days: number(w.result_max_age_days),
            default_route: w.default_route.clone(),
            default_max_minutes: number(w.default_max_minutes),
            allowed_routes: w.allowed_routes.clone(),
            max_permission: w.max_permission,
            max_per_parent: number(w.max_per_parent),
            approvals: w.approvals,
            parent_read_commands: w.parent_read_commands,
            yolo_grant: w.yolo_grant,
        }
    }

    /// The complete rules to save. The host replaces the whole object, so this
    /// starts from `base` and keeps every field the form does not show, including
    /// fields a newer host or client wrote.
    /// The rules to save after the host's copy may have changed: the host's
    /// `fresh` rules with only what this person changed since `opened` applied,
    /// field by field and placement rule by rule. Clearing a field to "not set"
    /// is a change. Another device's change to any other field, and fields the
    /// phone does not know, stay as the host has them.
    pub(crate) fn rebase(
        &self,
        opened: &RulesDraft,
        fresh: Option<&ProjectWorkers>,
    ) -> Result<ProjectWorkers, String> {
        let mut next = Self::from_workers(fresh);
        macro_rules! text {
            ($($field:ident),*) => {$(
                if self.$field.trim() != opened.$field.trim() {
                    next.$field = self.$field.clone();
                }
            )*};
        }
        macro_rules! choice {
            ($($field:ident),*) => {$(
                if self.$field != opened.$field {
                    next.$field = self.$field.clone();
                }
            )*};
        }
        text!(
            placement_default,
            placement_os,
            background_placement,
            result_max_age_days,
            default_max_minutes,
            max_per_parent
        );
        choice!(
            results,
            default_route,
            allowed_routes,
            max_permission,
            approvals,
            parent_read_commands,
            yolo_grant
        );
        let (mine, before) = (named_rules(&self.named)?, named_rules(&opened.named)?);
        if mine != before {
            let mut rules = named_rules(&next.named)?;
            for key in before.keys().filter(|key| !mine.contains_key(*key)) {
                rules.remove(key);
            }
            for (key, host) in &mine {
                if before.get(key) != Some(host) {
                    rules.insert(key.clone(), host.clone());
                }
            }
            next.named = rules.into_iter().collect();
        }
        next.build(fresh)
    }

    pub(crate) fn build(&self, base: Option<&ProjectWorkers>) -> Result<ProjectWorkers, String> {
        let mut workers = base.cloned().unwrap_or_default();
        let named = named_rules(&self.named)?;
        let default = repository(&self.placement_default);
        let os = repository(&self.placement_os);
        workers.placement = (default.is_some() || os.is_some() || !named.is_empty())
            .then_some(ProjectPlacement { default, os, named });
        workers.background_placement = repository(&self.background_placement);
        workers.results = self.results;
        workers.result_max_age_days =
            parse_number(&self.result_max_age_days, "Days to keep results")?;
        workers.default_route = self.default_route.clone();
        workers.default_max_minutes =
            parse_number(&self.default_max_minutes, "The default time limit")?;
        if self.allowed_routes.as_ref().is_some_and(Vec::is_empty) {
            return Err("Choose at least one allowed route, or turn that guardrail off.".into());
        }
        workers.allowed_routes = self.allowed_routes.clone();
        workers.max_permission = self.max_permission;
        workers.max_per_parent = parse_number(&self.max_per_parent, "Workers per session")?;
        workers.approvals = self.approvals;
        workers.parent_read_commands = self.parent_read_commands;
        workers.yolo_grant = self.yolo_grant;
        projects::validate_workers(&workers)?;
        Ok(workers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Runtime;

    fn project(id: &str, folders: &[&str]) -> Project {
        Project {
            id: id.into(),
            name: id.into(),
            repository: None,
            repository_id: None,
            folders: folders.iter().map(PathBuf::from).collect(),
            pinned_at: None,
            workers: None,
            new_session: None,
            yolo_grant_folders: Vec::new(),
            repo_actions: Vec::new(),
            worktree_hooks: None,
        }
    }

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn recent(project: &str, id: &str, at: i64, live: bool) -> Recent {
        Recent {
            scope: scope(project),
            id: id.into(),
            title: id.into(),
            updated_at: at,
            status: Status::Idle,
            live,
            role: crate::session_tree::Role::Lead,
            parent_hint: None,
            parent: None,
            handoff: false,
        }
    }

    #[test]
    fn an_unowned_folder_offers_a_project_once_on_its_first_lead() {
        use crate::session_tree::Role;
        let mut worker = recent("/work/loose", "worker", 9, true);
        worker.role = Role::Worker { job_id: Some(1) };
        let activity = [
            worker,
            recent("/work/ox", "owned", 8, false),
            recent("/work/loose", "first", 7, false),
            recent("/work/loose", "second", 6, false),
            recent("/work/other", "elsewhere", 5, false),
        ];
        let projects = [project("OX", &["/work/ox"])];
        let rows = recent_rows(&activity, &projects, None, "", &FoldState::default(), true);
        let offered: Vec<_> = unowned_folder_rows(&rows, &activity, &projects)
            .map(|index| match &rows[index] {
                RecentRow::Thread(node) => activity[node.item].id.as_str(),
                _ => panic!("only a thread carries the offer"),
            })
            .collect();
        assert_eq!(offered, ["first", "elsewhere"]);
    }

    #[test]
    fn home_search_and_project_keep_guardian_reviews_under_their_recorded_lead() {
        use crate::session_tree::Role;
        let lead = recent("/work/ox", "PR 514", 7, true);
        let ordinary = recent("/work/ox", "Guardian review", 9, true);
        let mut guardian = recent("/worker/tree", "guardian-id", 10, false);
        guardian.title = ordinary.title.clone();
        guardian.role = Role::Subagent;
        guardian.parent = Some(ParentLookup::HostScope {
            scope: lead.scope.clone(),
            id: lead.id.clone(),
        });
        let mut live = guardian.clone();
        live.live = true;
        live.role = Role::Lead;
        live.parent = None;
        live.status = Status::NeedsApproval;
        let mut orphan = recent("/work/ox", "unresolved", 11, false);
        orphan.role = Role::Worker { job_id: Some(12) };
        let projects = [project("OX", &["/work/ox"])];
        for duplicates in [
            [live.clone(), guardian.clone()],
            [guardian.clone(), live.clone()],
        ] {
            let activity = recent_activity(
                [ordinary.clone(), lead.clone(), orphan.clone()]
                    .into_iter()
                    .chain(duplicates),
            );
            let worker = activity.iter().find(|r| r.id == "guardian-id").unwrap();
            assert!(worker.live);
            assert_eq!(worker.role, Role::Subagent);
            assert_eq!(worker.parent, guardian.parent);
            let mut fold = FoldState::default();
            for project_id in [None, Some("OX")] {
                let rows = recent_rows(&activity, &projects, project_id, "", &fold, false);
                let sessions = |rows: &[RecentRow]| {
                    rows.iter()
                        .filter_map(|row| match row {
                            RecentRow::Thread(node) => Some((node.key.1.clone(), node.depth)),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    sessions(&rows),
                    [
                        ("PR 514".into(), 0),
                        ("guardian-id".into(), 1),
                        ("Guardian review".into(), 0)
                    ]
                );
                assert!(matches!(
                    rows.last(),
                    Some(RecentRow::OtherWorkers {
                        count: 1,
                        waiting: 0
                    })
                ));
                if project_id.is_some() {
                    assert!(matches!(
                        rows.first(),
                        Some(RecentRow::Section("NEEDS YOU", 1))
                    ));
                }
                fold.toggle((lead.scope.clone(), lead.id.clone()), true);
                assert_eq!(
                    sessions(&recent_rows(
                        &activity, &projects, project_id, "", &fold, false
                    ))
                    .len(),
                    2
                );
                assert_eq!(
                    sessions(&recent_rows(
                        &activity, &projects, project_id, "guardian", &fold, false
                    )),
                    sessions(&rows)
                );
                let others = recent_rows(&activity, &projects, project_id, "", &fold, true);
                assert!(
                    matches!(&others[others.len()-2..], [RecentRow::OtherWorkers { count: 1, waiting: 0 }, RecentRow::Thread(node)] if node.key.1=="unresolved")
                );
                assert_eq!(others.iter().filter(|row| row.starts_family()).count(), 3);
                fold.clear();
            }
        }
    }

    #[test]
    fn an_unattached_approval_is_actionable_on_the_first_page_of_home_and_projects() {
        let projects = [project("OX", &["/work/ox"])];
        let mut orphan = recent("/work/ox", "orphan", 1, true);
        orphan.role = session_tree::Role::Subagent;
        let mut child = recent("/work/ox", "review", 0, true);
        child.role = session_tree::Role::Subagent;
        child.status = Status::NeedsApproval;
        child.parent = Some(ParentLookup::HostScope {
            scope: orphan.scope.clone(),
            id: orphan.id.clone(),
        });
        let activity = recent_activity(
            (0..12)
                .map(|i| recent("/work/ox", &format!("lead-{i}"), i + 5, true))
                .chain([orphan, child]),
        );
        for project in [None, Some("OX")] {
            let rows = recent_rows(
                &activity,
                &projects,
                project,
                "",
                &FoldState::default(),
                false,
            );
            assert!(matches!(
                rows.first(),
                Some(RecentRow::OtherWorkers {
                    count: 2,
                    waiting: 1
                })
            ));
            let expanded = recent_rows(
                &activity,
                &projects,
                project,
                "",
                &FoldState::default(),
                true,
            );
            assert!(
                matches!(&expanded[..3], [RecentRow::OtherWorkers { waiting: 1, .. }, RecentRow::Thread(parent), RecentRow::Thread(child)] if parent.key.1 == "orphan" && child.key.1 == "review" && child.depth == 1)
            );
            assert!(session_tree::other_workers_label(2, 1).contains("Needs you"));
        }
    }

    #[test]
    fn signed_handoff_wins_over_an_incomplete_duplicate_worker_record() {
        let mut handoff = recent("/w", "handoff", 1, false);
        handoff.handoff = true;
        let mut live = recent("/w", "handoff", 2, true);
        live.role = session_tree::Role::Worker { job_id: None };
        for duplicates in [
            [live.clone(), handoff.clone()],
            [handoff.clone(), live.clone()],
        ] {
            let rows = recent_activity(duplicates);
            assert!(rows[0].live && rows[0].handoff);
            assert_eq!(rows[0].role, session_tree::Role::Lead);
        }
    }

    #[test]
    fn home_search_finds_projects_and_their_owned_sessions() {
        let mut studio = project("Studio", &["/work/backend", "/work/ios"]);
        studio.repository = Some("github.com/team/camera".into());
        let session = recent("/work/ios/main", "Fix color", 1, true);
        assert!(project_matches("CAMERA backend", &studio));
        assert!(!project_matches("audio", &studio));
        let projects = [studio];
        assert!(session.matches("studio COLOR codex", &projects));
        assert!(session.matches("camera ios", &projects));
        assert!(!session.matches("camera android", &projects));
        assert!(!session.matches("studio", &[]));
    }

    #[test]
    fn capability_falls_back_to_folders() {
        let caps = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(support(&caps(&[])), Support::default());
        assert_eq!(
            support(&caps(&["project_directory", PROJECTS])),
            Support {
                projects: true,
                ..Support::default()
            }
        );
        assert_eq!(
            support(&caps(&[PROJECTS, PROJECT_WORKER_RULES])),
            Support {
                projects: true,
                worker_rules: true,
                ..Support::default()
            }
        );
        let read_commands = ox_desk_core::host_protocol::PROJECT_READ_WORKER_COMMANDS;
        assert!(!support(&caps(&[PROJECTS, PROJECT_WORKER_RULES])).read_worker_commands);
        assert!(
            support(&caps(&[PROJECTS, PROJECT_WORKER_RULES, read_commands])).read_worker_commands
        );
        assert!(!support(&caps(&[PROJECTS, read_commands])).read_worker_commands);
        // Worker rules belong to defined projects; one without the other is not offered.
        assert!(!support(&caps(&[PROJECT_WORKER_RULES])).worker_rules);
        assert!(support(&caps(&[SCRATCH])).scratch);
        assert!(support(&caps(&[PROJECTS, PROJECTS_REPAIR])).repair);
        assert!(!support(&caps(&[PROJECTS_REPAIR])).repair);
        // Folder creation belongs to the folder browser, which works without projects.
        // An older host does not list it, so the phone hides "New folder".
        assert!(support(&caps(&[CREATE_FOLDER])).create_folder);
        assert!(!support(&caps(&[PROJECTS, SCRATCH])).create_folder);
    }

    #[test]
    fn pinned_come_first_newest_pin_first_and_the_rest_by_name() {
        let mut a = project("a", &["/a"]);
        a.name = "zeta".into();
        let mut b = project("b", &["/b"]);
        b.name = "Alpha".into();
        let mut c = project("c", &["/c"]);
        c.name = "beta".into();
        c.pinned_at = Some(10);
        let mut d = project("d", &["/d"]);
        d.pinned_at = Some(20);
        let all = [a, b, c, d];
        let s = sections(&all);
        let ids = |v: &[&Project]| v.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&s.pinned), ["d", "c"]);
        assert_eq!(ids(&s.others), ["b", "a"]);
        assert!(sections(&[]).pinned.is_empty());
    }

    #[test]
    fn subtitle_prefers_the_repository_and_counts_folders() {
        let mut p = project("p", &["/home/me/src/ox"]);
        assert_eq!(subtitle(&p), "…/src/ox");
        p.folders.push("/srv/ox-docs".into());
        assert_eq!(subtitle(&p), "…/src/ox · 2 folders");
        p.repository = Some("github.com/oxstack/ox".into());
        assert_eq!(subtitle(&p), "github.com/oxstack/ox · 2 folders");
    }

    #[test]
    fn status_aggregates_every_folder_and_leaves_nested_projects_alone() {
        let projects = [
            project("ox", &["/w/ox", "/w/ox-web"]),
            project("docs", &["/w/ox/docs"]),
        ];
        let at = |path: &'static str, s: Status| (Path::new(path), s);
        let scopes = [
            at("/w/ox-web", Status::Live),
            at("/w/ox/docs/site", Status::NeedsApproval),
            at("/elsewhere", Status::NeedsApproval),
        ];
        assert_eq!(status(&projects, "ox", scopes), Status::Live);
        assert_eq!(status(&projects, "docs", scopes), Status::NeedsApproval);
        let more = [
            at("/w/ox/src", Status::NeedsApproval),
            at("/w/ox-web", Status::Live),
        ];
        assert_eq!(status(&projects, "ox", more), Status::NeedsApproval);
        assert_eq!(status(&projects, "ox", []), Status::Idle);
        assert_eq!(session_status("running", true), Status::NeedsApproval);
        assert_eq!(session_status("running", false), Status::Live);
        assert_eq!(session_status("idle", false), Status::Idle);
        assert_eq!(owner_name(&projects, Path::new("/w/ox/docs")), Some("docs"));
        assert_eq!(owner_name(&projects, Path::new("/w/oxide")), None);
    }

    #[test]
    fn activity_lists_project_and_unassigned_sessions_once_newest_first() {
        let rows = vec![
            recent("/w/ox/sub", "owned", 99, true),
            recent("/tmp/a", "t1", 5, false),
            recent("/tmp/b", "t2", 7, false),
            recent("/tmp/a", "t1", 3, true),
            recent("/home/me", "t3", 6, false),
            recent("/home/me", "t3", 8, false),
        ];
        let out = recent_activity(rows);
        let got: Vec<_> = out
            .iter()
            .map(|r| (r.id.as_str(), r.updated_at, r.live))
            .collect();
        // The live row wins over history; between two history rows the newer one.
        assert_eq!(
            got,
            [
                ("owned", 99, true),
                ("t3", 8, false),
                ("t2", 7, false),
                ("t1", 3, true)
            ]
        );
        // Home shows a first page and offers the rest behind "Show more".
        assert_eq!(recent_shown(3, 0), 3);
        assert_eq!(recent_shown(30, 0), RECENT_PAGE);
        assert_eq!(recent_shown(30, 2 * RECENT_PAGE), 2 * RECENT_PAGE);
        assert_eq!(recent_shown(10, 2 * RECENT_PAGE), 10);
    }

    #[test]
    fn edit_requests_are_the_host_protocol_frames() {
        let json = |e: &ProjectEdit| serde_json::to_value(e).unwrap();
        assert_eq!(
            json(&create_from_folder(Path::new("/home/me/src/ox"))),
            serde_json::json!({"type":"create","name":"ox","folders":["/home/me/src/ox"]})
        );
        assert_eq!(
            json(&create(" OX ", "  oxstack/ox ", vec!["/a".into(), "/a".into()]).unwrap()),
            serde_json::json!({"type":"create","name":"OX","repository":"oxstack/ox","folders":["/a"]})
        );
        assert!(create("", "", vec!["/a".into()]).is_err());
        assert!(create("x", "", vec![]).is_err());
        assert_eq!(
            json(&rename("p1", "New").unwrap()),
            serde_json::json!({"type":"update","project":"p1","name":"New"})
        );
        assert!(rename("p1", " ").is_err());
        // A blank repository is sent as null, which clears it; absent leaves it.
        assert_eq!(
            json(&set_repository("p1", "  ")),
            serde_json::json!({"type":"update","project":"p1","repository":null})
        );
        assert_eq!(
            json(&set_repository("p1", "https://github.com/o/r")),
            serde_json::json!({"type":"update","project":"p1","repository":"https://github.com/o/r"})
        );
        let p = project("p1", &["/a"]);
        assert_eq!(
            json(&add_folder(&p, Path::new("/b")).unwrap()),
            serde_json::json!({"type":"update","project":"p1","folders":["/a","/b"]})
        );
        assert!(add_folder(&p, Path::new("/a")).is_err());
        assert!(remove_folder(&p, Path::new("/a")).is_err(), "not the last");
        let two = project("p1", &["/a", "/b"]);
        assert_eq!(
            json(&remove_folder(&two, Path::new("/a")).unwrap().unwrap()),
            serde_json::json!({"type":"update","project":"p1","folders":["/b"]})
        );
        assert_eq!(remove_folder(&two, Path::new("/c")), Ok(None));
        assert_eq!(
            json(&pin(&p, true)),
            serde_json::json!({"type":"pin","project":"p1","pinned":true})
        );
        assert_eq!(json(&repair()), serde_json::json!({"type":"repair"}));
        assert_eq!(
            json(&delete(&p)),
            serde_json::json!({"type":"delete","project":"p1"})
        );
        assert_eq!(
            json(&save_workers(
                "p1",
                ProjectWorkers {
                    max_per_parent: Some(2),
                    ..Default::default()
                }
            )),
            serde_json::json!({"type":"update","project":"p1","workers":{"max_per_parent":2}})
        );
        // Every request parses as the host reads it.
        for edit in [
            create_from_folder(Path::new("/x")),
            set_repository("p", ""),
            repair(),
        ] {
            let back: ProjectEdit = serde_json::from_value(json(&edit)).unwrap();
            assert_eq!(back, edit);
        }
    }

    #[test]
    fn a_repaired_file_shows_its_notes_until_dismissed() {
        let mut health = FileHealth::default();
        health.listed(Some(
            "The projects file is not valid JSON at line 3.".into(),
        ));
        assert!(health.error.is_some() && health.notes.is_empty());
        health.listed(Some("  ".into()));
        assert_eq!(health.error, None, "a blank sentence is no error");
        health.listed(Some("unreadable".into()));
        health.repaired(vec![
            "Kept a backup copy at /s/projects.json.bak.".into(),
            "Dropped the worker rules of OX: unknown route.".into(),
        ]);
        assert_eq!(health.error, None);
        assert_eq!(health.notes.len(), 2);
        // The refresh after a repair keeps the notes on screen.
        health.listed(None);
        assert_eq!(health.notes.len(), 2);
        health.dismiss();
        assert_eq!(health, FileHealth::default());
        health.listed(Some("unreadable".into()));
        assert_eq!(health.shown_error(), Some("unreadable"));
        health.dismiss_error();
        assert_eq!(health.shown_error(), None);
        health.listed(Some("unreadable".into()));
        assert_eq!(health.shown_error(), None);
        health.listed(Some("different error".into()));
        assert_eq!(health.shown_error(), Some("different error"));
    }

    #[test]
    fn older_listings_and_replies_are_dropped() {
        assert!(is_current(None, Some(1)));
        assert!(is_current(Some(4), None), "an older host reports none");
        assert!(is_current(Some(4), Some(4)));
        assert!(is_current(Some(4), Some(5)));
        assert!(!is_current(Some(5), Some(4)));
    }

    #[test]
    fn worker_routes_include_open_code_and_keep_each_route_once() {
        let opencode = Runtime::OpenCode.route(Some("provider/model".into()));
        let routes = [
            Route::CODEX_SUBSCRIPTION,
            Route::CODEX_SUBSCRIPTION,
            Runtime::Antigravity.route(None),
            Runtime::Claude.route(Some("fast".into())),
            opencode.clone(),
            opencode,
        ];
        assert_eq!(
            worker_routes(&routes),
            [
                routes[0].clone(),
                routes[2].clone(),
                routes[3].clone(),
                routes[4].clone()
            ]
        );
    }

    #[test]
    fn rules_round_trip_keeps_unknown_fields_and_not_set_values() {
        let mut base = ProjectWorkers {
            results: Some(ProjectResults::Ref),
            max_per_parent: Some(3),
            yolo_grant: Some(false),
            ..Default::default()
        };
        base.extra
            .insert("future".into(), serde_json::json!({"kept": true}));
        let mut draft = RulesDraft::from_workers(Some(&base));
        assert_eq!(draft.max_per_parent, "3");
        assert_eq!(
            draft.yolo_grant,
            Some(false),
            "explicit false is not 'not set'"
        );
        assert_eq!(draft.approvals, None);
        // Untouched, the rules save back unchanged.
        assert_eq!(draft.build(Some(&base)).unwrap(), base);
        draft.max_per_parent = " ".into();
        draft.approvals = Some(WorkerApprovals::Operator);
        draft.placement_os = "linux".into();
        draft.named = vec![("gpu".into(), "label:gpu".into()), (" ".into(), "".into())];
        draft.allowed_routes = Some(vec![Route::CODEX_SUBSCRIPTION]);
        draft.max_permission = Some(Level::Write);
        let saved = draft.build(Some(&base)).unwrap();
        assert_eq!(saved.max_per_parent, None);
        assert_eq!(saved.approvals, Some(WorkerApprovals::Operator));
        assert_eq!(saved.extra["future"], serde_json::json!({"kept": true}));
        let placement = saved.placement.unwrap();
        assert_eq!(placement.os.as_deref(), Some("linux"));
        assert_eq!(placement.default, None);
        assert_eq!(placement.named["gpu"], "label:gpu");
        assert_eq!(RulesDraft::from_workers(None), RulesDraft::default());
        assert_eq!(
            RulesDraft::default().build(None).unwrap(),
            ProjectWorkers::default()
        );
    }

    #[test]
    fn a_retry_keeps_another_devices_rules_and_this_phones_changes() {
        let opened_rules = ProjectWorkers {
            max_per_parent: Some(2),
            approvals: Some(WorkerApprovals::Operator),
            placement: Some(ProjectPlacement {
                named: [("gpu".to_owned(), "studio".to_owned())].into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let opened = RulesDraft::from_workers(Some(&opened_rules));
        // This phone sets a time limit, clears the approvals rule and adds a rule.
        let mut mine = opened.clone();
        mine.default_max_minutes = "45".into();
        mine.approvals = None;
        mine.named.push(("big".into(), "label:big".into()));
        // Meanwhile the desktop added a guardrail, changed the gpu rule and wrote a
        // field this phone does not know.
        let mut fresh = opened_rules.clone();
        fresh.allowed_routes = Some(vec![Route::CODEX_SUBSCRIPTION]);
        fresh
            .placement
            .as_mut()
            .unwrap()
            .named
            .insert("gpu".into(), "tower".into());
        fresh.extra.insert("newer".into(), serde_json::json!(1));
        let saved = mine.rebase(&opened, Some(&fresh)).unwrap();
        assert_eq!(saved.allowed_routes, Some(vec![Route::CODEX_SUBSCRIPTION]));
        assert_eq!(saved.default_max_minutes, Some(45));
        assert_eq!(
            saved.approvals, None,
            "a field the phone cleared stays cleared"
        );
        assert_eq!(saved.max_per_parent, Some(2));
        let named = &saved.placement.as_ref().unwrap().named;
        assert_eq!(named["gpu"], "tower");
        assert_eq!(named["big"], "label:big");
        assert_eq!(saved.extra["newer"], serde_json::json!(1));
        // Removing a rule the phone opened with removes it, whatever else changed.
        let mut removed = opened.clone();
        removed.named.clear();
        let saved = removed.rebase(&opened, Some(&fresh)).unwrap();
        assert!(saved.placement.is_none_or(|p| !p.named.contains_key("gpu")));
        // Nothing changed: the host's fresh rules go back unchanged.
        assert_eq!(opened.rebase(&opened, Some(&fresh)).unwrap(), fresh);
    }

    #[test]
    fn folder_edits_apply_to_the_freshest_list_and_scalars_only_when_changed() {
        // The phone held [A] and tapped "Add" for B while another device added C.
        // The host refused the stale edit and the phone read the list again; the
        // edit a retry builds comes from that fresh list, so C stays.
        let fresh = project("p1", &["/a", "/c"]);
        let json = |e: &ProjectEdit| serde_json::to_value(e).unwrap();
        assert_eq!(
            json(&add_folder(&fresh, Path::new("/b")).unwrap()),
            serde_json::json!({"type":"update","project":"p1","folders":["/a","/c","/b"]})
        );
        // Removing a folder another device already removed asks nothing of the host.
        assert_eq!(remove_folder(&fresh, Path::new("/b")), Ok(None));
        assert_eq!(
            json(&remove_folder(&fresh, Path::new("/a")).unwrap().unwrap()),
            serde_json::json!({"type":"update","project":"p1","folders":["/c"]})
        );
        // An untouched name or repository is never sent, so it cannot put back a
        // value another device changed since the form opened.
        assert!(rename_if_changed("p1", "OX", " OX ").is_none());
        assert_eq!(
            json(&rename_if_changed("p1", "OX", "OX Mobile").unwrap().unwrap()),
            serde_json::json!({"type":"update","project":"p1","name":"OX Mobile"})
        );
        assert!(repository_if_changed("p1", Some("github.com/o/r"), "github.com/o/r ").is_none());
        assert!(repository_if_changed("p1", None, "  ").is_none());
        assert_eq!(
            json(&repository_if_changed("p1", Some("github.com/o/r"), "").unwrap()),
            serde_json::json!({"type":"update","project":"p1","repository":null})
        );
        assert!(repository_if_changed("p1", None, "o/r").is_some());
    }

    #[test]
    fn rules_refuse_what_the_host_would_refuse() {
        let bad = |f: fn(&mut RulesDraft)| {
            let mut d = RulesDraft::default();
            f(&mut d);
            d.build(None).unwrap_err()
        };
        assert!(bad(|d| d.max_per_parent = "two".into()).contains("whole number"));
        assert!(bad(|d| d.default_max_minutes = "0".into()).contains("10080"));
        assert!(bad(|d| d.default_max_minutes = "10081".into()).contains("10080"));
        assert!(bad(|d| d.result_max_age_days = "0".into()).contains("one day"));
        assert!(bad(|d| d.allowed_routes = Some(vec![])).contains("at least one"));
        assert!(bad(|d| d.named = vec![("a".into(), "".into())]).contains("both"));
        assert!(bad(|d| d.named = vec![("os".into(), "x".into())]).contains("not a placement"));
        assert!(
            bad(|d| d.named = vec![("a".into(), "x".into()), (" a".into(), "y".into())])
                .contains("two placement rules")
        );
    }

    #[test]
    fn worktree_name_trims_blank_and_forwards_long_names_to_host() {
        assert_eq!(normalize_worktree_name(""), None);
        assert_eq!(normalize_worktree_name("   "), None);
        assert_eq!(
            normalize_worktree_name(" feature-login "),
            Some("feature-login".into())
        );
        let long = "x".repeat(200);
        assert_eq!(normalize_worktree_name(&long), Some(long));
    }
}
