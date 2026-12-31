//! Projects a host defines (`ox_desk_core::projects`), as the desktop groups, orders and
//! edits them. Hosts without `host_protocol::PROJECTS` keep the per-folder behaviour.
use ox_desk_core::{
    host_protocol::{Project, ProjectEdit},
    projects::{folder_name, owner},
};
use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

pub(crate) mod workers;
pub(crate) use ox_desk_core::host_protocol::PROJECT_WORKER_RULES as WORKER_RULES;

/// The sidebar title of the group that holds sessions outside every defined project.
pub(crate) const UNASSIGNED: &str = "Recent · no project";

/// What a host that advertises `PROJECTS` reported. Hosts without it report nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Defined {
    pub projects: Vec<Project>,
    /// The host advertises `WORKER_RULES`.
    pub worker_rules: bool,
    pub read_worker_commands: bool,
    /// The routes the host offers, for the worker rules' route choices.
    pub routes: Vec<ox_desk_core::store::Route>,
    /// The host starts threads in a new folder of their own (`host_protocol::SCRATCH`).
    pub scratch: bool,
    /// The host makes Git worktrees for sessions (`host_protocol::WORKTREES`) and stores
    /// where a project's new sessions start.
    pub worktrees: bool,
    /// The host supports routine gate commands and per-run worktree isolation (`routine_gates`).
    pub routine_gates: bool,
    /// Why the host cannot read its projects file, as its sentence for the user.
    pub error: Option<String>,
    /// The host can repair that file (`host_protocol::PROJECTS_REPAIR`).
    pub repair: bool,
    /// The projects file's revision this listing or reply reflects; sent back with each
    /// edit so the host refuses one made against an older state. Older hosts send none.
    pub revision: Option<u64>,
    /// The host stores a default route for new threads (`host_protocol::NEW_THREAD_ROUTE`).
    pub thread_default: bool,
    /// That default, which may name a route `routes` no longer offers.
    pub new_thread_route: Option<ox_desk_core::store::Route>,
}

/// The host's answer to a project edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Edited {
    pub projects: Vec<Project>,
    /// What a repair kept and dropped.
    pub notes: Vec<String>,
    pub revision: Option<u64>,
    /// The default route for new threads after the edit.
    pub new_thread_route: Option<ox_desk_core::store::Route>,
}

/// Where a new thread starts, or why the person has to choose.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ThreadRoute {
    Start(ox_desk_core::store::Route),
    /// No usable route: ask. `unavailable` is a default the host no longer offers.
    Ask {
        unavailable: Option<ox_desk_core::store::Route>,
    },
}

/// The route one-click New thread starts on, preferring a *standard* agent
/// route: the host's default, then the current or last subscription route the
/// host offers, then the first offered subscription route that can run OX
/// workers. A host that lists no routes (older host) keeps the existing
/// current-or-last behaviour. An API alias the person used last is not a
/// standard agent route, so it is skipped in favour of a harness that can
/// start a worker. A host that offers no standard route at all (an API-only
/// person) still starts rather than asking: the route in use, then the last
/// one, then the first route offered.
pub(crate) fn standard_thread_route(
    default: Option<&ox_desk_core::store::Route>,
    offered: &[ox_desk_core::store::Route],
    in_use: Option<&ox_desk_core::store::Route>,
    last: Option<&ox_desk_core::store::Route>,
) -> ThreadRoute {
    if let Some(default) = default {
        return if offered.contains(default) {
            ThreadRoute::Start(default.clone())
        } else {
            ThreadRoute::Ask {
                unavailable: Some(default.clone()),
            }
        };
    }
    if offered.is_empty() {
        // An older host does not list its routes; keep the route in use.
        return in_use
            .or(last)
            .cloned()
            .map_or(ThreadRoute::Ask { unavailable: None }, ThreadRoute::Start);
    }
    let standard = |r: &&ox_desk_core::store::Route| {
        !r.is_api() && r.runtime.supports_workers() && offered.contains(*r)
    };
    let usable = |r: &&ox_desk_core::store::Route| offered.contains(*r);
    in_use
        .filter(standard)
        .or_else(|| last.filter(standard))
        .or_else(|| offered.iter().find(|r| standard(r)))
        .or_else(|| in_use.filter(usable))
        .or_else(|| last.filter(usable))
        .or_else(|| offered.first())
        .cloned()
        .map_or(ThreadRoute::Ask { unavailable: None }, ThreadRoute::Start)
}

/// Set the default route for new threads, or clear it.
pub(crate) fn set_thread_route(route: Option<ox_desk_core::store::Route>) -> ProjectEdit {
    ProjectEdit::NewThreadRoute { route }
}

/// The routes to offer for a new thread, each with whether it is the default.
pub(crate) fn thread_routes(defined: &Defined) -> Vec<(ox_desk_core::store::Route, bool)> {
    defined
        .routes
        .iter()
        .filter(|r| ox_desk_core::projects::validate_thread_route(r).is_ok())
        .map(|r| (r.clone(), defined.new_thread_route.as_ref() == Some(r)))
        .collect()
}

/// Send several edits to one host one after another, each made against the revision the
/// previous answer returned: the host raises its revision with every saved edit, so edits
/// sent side by side with one revision would all but the first be refused as stale.
/// Returns the last answer and the refusal that stopped the run, if any.
pub(crate) fn in_order<E>(
    edits: Vec<ProjectEdit>,
    mut revision: Option<u64>,
    mut send: impl FnMut(ProjectEdit, Option<u64>) -> Result<Edited, E>,
) -> (Option<Edited>, Option<E>) {
    let mut last = None;
    for edit in edits {
        match send(edit, revision) {
            Ok(edited) => {
                revision = edited.revision.or(revision);
                last = Some(edited);
            }
            Err(e) => return (last, Some(e)),
        }
    }
    (last, None)
}

/// The host's refusal of an edit made against an older revision.
pub(crate) const STALE: &str = "Projects changed on the host. Refresh and try again.";

/// What the project editor holds besides its text fields: the project it diffs against,
/// the folders as edited, the host's other projects and the revision it edits.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Session {
    /// The project as the editor opened it. What the person changed is measured against
    /// this, never against a copy refreshed since.
    pub opened: Option<Project>,
    /// The host's current copy of the project, which an edit is applied onto.
    pub project: Option<Project>,
    /// The folders as edited.
    pub folders: Vec<PathBuf>,
    pub others: Vec<Project>,
    pub revision: Option<u64>,
}
impl Session {
    /// The host took an edit: follow its new state.
    pub(crate) fn saved(&mut self, edited: &Edited) {
        if let Some(p) = &mut self.project
            && let Some(now) = edited.projects.iter().find(|n| n.id == p.id)
        {
            *p = now.clone();
        }
        self.others.clone_from(&edited.projects);
        self.revision = edited.revision.or(self.revision);
    }
    /// Whether a refusal says another client changed the projects first, so the editor
    /// should read them again before the person retries.
    pub(crate) fn stale(message: &str) -> bool {
        message == STALE
    }
    /// A fresh listing after a stale refusal: retrying now edits against it. The project
    /// it diffs against and everything the person typed stay, so a retry sends only the
    /// person's own changes.
    pub(crate) fn reread(&mut self, fresh: &Defined) {
        if let Some(p) = &mut self.project
            && let Some(now) = fresh.find(&p.id)
        {
            *p = now.clone();
        }
        self.others.clone_from(&fresh.projects);
        self.revision = fresh.revision;
    }
}

/// The folders to save: the host's current folders with only this person's additions and
/// removals since `opened` applied. A folder another device added stays; removing one it
/// already removed is no error.
pub(crate) fn rebase_folders(
    opened: &[PathBuf],
    mine: &[PathBuf],
    current: &[PathBuf],
) -> Vec<PathBuf> {
    let removed: Vec<_> = opened.iter().filter(|f| !mine.contains(f)).collect();
    let mut folders: Vec<PathBuf> = current
        .iter()
        .filter(|f| !removed.contains(f))
        .cloned()
        .collect();
    folders.extend(mine.iter().filter(|f| !opened.contains(f)).cloned());
    ox_desk_core::projects::dedup_folders(folders)
}

/// Whether something at `incoming` may replace what is held at `held`. Without revisions
/// (an older host) the newest answer wins.
pub(crate) fn current(held: Option<u64>, incoming: Option<u64>) -> bool {
    !matches!((held, incoming), (Some(h), Some(i)) if i < h)
}

/// Take a listing unless it is older than what is held. Returns whether anything changed.
pub(crate) fn take_listing(held: &mut Option<Defined>, incoming: Option<Defined>) -> bool {
    if let (Some(h), Some(i)) = (held.as_ref(), incoming.as_ref())
        && !current(h.revision, i.revision)
    {
        return false;
    }
    if *held == incoming {
        return false;
    }
    *held = incoming;
    true
}

impl Defined {
    /// Take the projects an edit returned, unless a newer listing is already held.
    pub(crate) fn take(&mut self, edited: &Edited) -> bool {
        if !current(self.revision, edited.revision)
            || (self.projects == edited.projects
                && self.revision >= edited.revision
                && (!self.thread_default || self.new_thread_route == edited.new_thread_route))
        {
            return false;
        }
        self.projects.clone_from(&edited.projects);
        self.revision = self.revision.max(edited.revision);
        if self.thread_default {
            self.new_thread_route.clone_from(&edited.new_thread_route);
        }
        true
    }
}
impl Defined {
    /// What a host that defines projects reported for a project listing.
    pub(crate) fn listed(
        directory: Option<ox_desk_core::host_protocol::ProjectDirectory>,
        caps: &[String],
    ) -> Self {
        let has = |cap: &str| caps.iter().any(|c| c == cap);
        let directory = directory.unwrap_or(ox_desk_core::host_protocol::ProjectDirectory {
            checkouts: Vec::new(),
            routes: Vec::new(),
            projects: Vec::new(),
            projects_error: None,
            projects_revision: None,
            new_thread_route: None,
        });
        Self {
            projects: directory.projects,
            worker_rules: has(WORKER_RULES),
            read_worker_commands: has(WORKER_RULES)
                && has(ox_desk_core::host_protocol::PROJECT_READ_WORKER_COMMANDS),
            routes: directory.routes,
            scratch: has(ox_desk_core::host_protocol::SCRATCH),
            worktrees: has(ox_desk_core::host_protocol::WORKTREES),
            routine_gates: has(ox_desk_core::routines::ROUTINE_GATES_CAPABILITY),
            error: directory.projects_error,
            repair: has(ox_desk_core::host_protocol::PROJECTS_REPAIR),
            revision: directory.projects_revision,
            thread_default: has(ox_desk_core::host_protocol::NEW_THREAD_ROUTE),
            new_thread_route: directory
                .new_thread_route
                .filter(|_| has(ox_desk_core::host_protocol::NEW_THREAD_ROUTE)),
        }
    }
}
impl Defined {
    pub(crate) fn find(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }
}

/// Repairing a host's unreadable projects file from the Projects page. The host keeps a
/// backup of the file and recovers what it can; its notes stay on screen until dismissed,
/// so nothing it dropped goes unnoticed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Repair {
    pub busy: bool,
    /// What the host said it did: where the backup is and what it dropped.
    pub notes: Vec<String>,
    /// The host's refusal, or why it could not be asked.
    pub error: Option<String>,
    /// The unreadable-file sentence the user already dismissed, so it stays hidden
    /// until the host reports a different error.
    pub dismissed_sentence: Option<String>,
}
impl Repair {
    /// Whether a request may go out now; marks it as sent.
    pub(crate) fn start(&mut self) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        self.error = None;
        true
    }
    pub(crate) fn finish(&mut self, result: Result<Vec<String>, String>) {
        self.busy = false;
        match result {
            Ok(notes) => self.notes.extend(notes),
            Err(e) => self.error = Some(e),
        }
    }
    pub(crate) fn dismiss(&mut self) {
        self.notes.clear();
        self.error = None;
    }
    pub(crate) fn dismiss_notice(&mut self, sentence: Option<String>) {
        self.dismiss();
        if sentence.is_some() {
            self.dismissed_sentence = sentence;
        }
    }
}

/// The supporting copy beside the repair action.
pub(crate) const REPAIR_COPY: &str = "Repair keeps a backup copy of the current file on the host and recovers every project it can. It says what it could not keep.";

/// What a window shows about a host's projects file: the host's sentence while it cannot
/// read it, the repair action when the host offers one, and a repair's outcome until
/// dismissed. The Projects page and the sidebar show the same thing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Notice {
    pub sentence: Option<String>,
    pub offer_repair: bool,
    pub busy: bool,
    pub notes: Vec<String>,
    pub error: Option<String>,
}
impl Notice {
    pub(crate) fn dismissable(&self) -> bool {
        self.sentence.is_some() || !self.notes.is_empty() || self.error.is_some()
    }
}
pub(crate) fn notice(defined: &Defined, repair: &Repair) -> Option<Notice> {
    let sentence = defined
        .error
        .clone()
        .filter(|error| repair.dismissed_sentence.as_deref() != Some(error.as_str()));
    let notice = Notice {
        offer_repair: sentence.is_some() && defined.repair,
        sentence,
        busy: repair.busy,
        notes: repair.notes.clone(),
        error: repair.error.clone(),
    };
    notice.dismissable().then_some(notice)
}

/// What each open host window last learned about its defined projects, by host id (None
/// for this computer), so a workbench can read its project's worker rules.
#[derive(Default)]
pub(crate) struct Known(pub std::collections::HashMap<Option<String>, Defined>);
impl gpui::Global for Known {}

/// The worker rules that apply in `folder`, inherited outward, and the routes its host offers.
pub(crate) fn rules_for<'a>(
    cx: &'a gpui::App,
    host: &Option<String>,
    folder: &Path,
) -> Option<(
    ox_desk_core::host_protocol::ProjectWorkers,
    &'a [ox_desk_core::store::Route],
)> {
    let defined = cx.try_global::<Known>()?.0.get(host)?;
    Some((
        effective_workers(&defined.projects, folder)?,
        &defined.routes,
    ))
}

/// The rules that apply in `folder`: field by field, the innermost project that sets one.
/// A nested project inherits what an enclosing project sets and it does not.
pub(crate) fn effective_workers(
    projects: &[Project],
    folder: &Path,
) -> Option<ox_desk_core::host_protocol::ProjectWorkers> {
    use ox_desk_core::host_protocol::{ProjectPlacement, ProjectWorkers};
    let owners = ox_desk_core::projects::owners(projects, folder);
    let layers: Vec<&ProjectWorkers> = owners.iter().filter_map(|p| p.workers.as_ref()).collect();
    if layers.is_empty() {
        return None;
    }
    macro_rules! first {
        ($field:ident) => {
            layers.iter().find_map(|w| w.$field.clone())
        };
    }
    let mut placement = ProjectPlacement::default();
    for w in layers.iter().rev() {
        if let Some(p) = &w.placement {
            placement.default = p.default.clone().or(placement.default);
            placement.os = p.os.clone().or(placement.os);
            placement.named.extend(p.named.clone());
        }
    }
    Some(ProjectWorkers {
        placement: (placement != ProjectPlacement::default()).then_some(placement),
        background_placement: first!(background_placement),
        results: first!(results),
        result_max_age_days: first!(result_max_age_days),
        default_route: first!(default_route),
        default_max_minutes: first!(default_max_minutes),
        allowed_routes: first!(allowed_routes),
        max_permission: first!(max_permission),
        max_per_parent: first!(max_per_parent),
        approvals: first!(approvals),
        parent_read_commands: first!(parent_read_commands),
        yolo_grant: first!(yolo_grant),
        extra: Default::default(),
    })
}

/// The route a worker sheet starts on: the project's default route when its host offers
/// it and it can run workers, else the session's own route.
pub(crate) fn sheet_route(
    session: &ox_desk_core::store::Route,
    rules: Option<(
        &ox_desk_core::host_protocol::ProjectWorkers,
        &[ox_desk_core::store::Route],
    )>,
) -> ox_desk_core::store::Route {
    rules
        .and_then(|(w, offered)| w.default_route.as_ref().filter(|r| offered.contains(r)))
        .filter(|r| r.runtime.supports_workers())
        .cloned()
        .unwrap_or_else(|| session.clone())
}

/// The project's guardrails, said as a note. They limit what an agent starts; a worker a
/// person starts from the sheet is not limited, so the sheet only shows them.
pub(crate) fn guardrail_note(
    workers: &ox_desk_core::host_protocol::ProjectWorkers,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(routes) = &workers.allowed_routes {
        parts.push(format!(
            "agents may start workers only on {}",
            routes
                .iter()
                .map(|r| r.label())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(level) = workers.max_permission {
        parts.push(format!(
            "agent workers run at most in {} mode",
            level.name()
        ));
    }
    if let Some(n) = workers.max_per_parent {
        parts.push(format!("{n} running at once per session"));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "Project rules: {}. A worker you start here is not limited by them.",
            parts.join("; ")
        )
    })
}

/// The sidebar group a session belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Group {
    /// A host without defined projects: one group per working folder, as before.
    Folder(PathBuf),
    /// A defined project, by its id on the host.
    Project(String),
    /// Outside every defined project.
    Recent,
}

pub(crate) fn group(defined: Option<&Defined>, cwd: &Path) -> Group {
    match defined {
        None => Group::Folder(cwd.to_path_buf()),
        Some(d) => owner(&d.projects, cwd).map_or(Group::Recent, |p| Group::Project(p.id.clone())),
    }
}

/// What orders defined project groups in the sidebar.
pub(crate) struct Rank<'a> {
    pub pinned_at: Option<u64>,
    /// The local order the user set with Move up and Move down.
    pub order: Option<i64>,
    pub active: bool,
    pub newest: i64,
    pub name: &'a str,
}

/// Pinned first, then the local order, then the most recently pinned, the active project,
/// the most recent session and the name: the same rules folder headers follow with stars.
pub(crate) fn compare(a: &Rank, b: &Rank) -> Ordering {
    b.pinned_at
        .is_some()
        .cmp(&a.pinned_at.is_some())
        .then_with(|| {
            a.order
                .unwrap_or(i64::MAX)
                .cmp(&b.order.unwrap_or(i64::MAX))
        })
        .then_with(|| b.pinned_at.cmp(&a.pinned_at))
        .then_with(|| b.active.cmp(&a.active))
        .then_with(|| b.newest.cmp(&a.newest))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
}

/// A Projects page row: projects with the same repository on any host are one row,
/// any other project is its own row on its host.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum RowKey<H> {
    Repository(String),
    Host(H, String),
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row<H> {
    pub key: RowKey<H>,
    /// Each host's project, in host order.
    pub members: Vec<(H, Project)>,
}
impl<H> Row<H> {
    pub(crate) fn name(&self) -> &str {
        &self.members[0].1.name
    }
    pub(crate) fn pinned_at(&self) -> Option<u64> {
        self.members.iter().filter_map(|(_, p)| p.pinned_at).max()
    }
    pub(crate) fn repository(&self) -> Option<&str> {
        self.members
            .iter()
            .find_map(|(_, p)| p.repository.as_deref())
    }
}

pub(crate) fn rows<H: Clone + Ord>(hosts: Vec<(H, Vec<Project>)>) -> Vec<Row<H>> {
    let mut rows: Vec<Row<H>> = Vec::new();
    for (host, projects) in hosts {
        for project in projects {
            let key = project.repository_id.clone().map_or_else(
                || RowKey::Host(host.clone(), project.id.clone()),
                RowKey::Repository,
            );
            match rows.iter_mut().find(|r| r.key == key) {
                Some(row) => row.members.push((host.clone(), project)),
                None => rows.push(Row {
                    key,
                    members: vec![(host.clone(), project)],
                }),
            }
        }
    }
    for row in &mut rows {
        row.members.sort_by(|a, b| a.0.cmp(&b.0));
    }
    rows.sort_by(|a, b| {
        b.pinned_at()
            .is_some()
            .cmp(&a.pinned_at().is_some())
            .then_with(|| b.pinned_at().cmp(&a.pinned_at()))
            .then_with(|| a.name().to_lowercase().cmp(&b.name().to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
    rows
}

/// The repository as typed: `owner/repo` or a Git URL. Blank means none.
pub(crate) fn repository(text: &str) -> Option<String> {
    Some(text.trim().to_owned()).filter(|t| !t.is_empty())
}

pub(crate) fn create(
    name: &str,
    repository_text: &str,
    folders: Vec<PathBuf>,
) -> Result<ProjectEdit, String> {
    let name = ox_desk_core::projects::name(name)?;
    let folders = ox_desk_core::projects::dedup_folders(folders);
    if folders.is_empty() {
        return Err("Add at least one folder.".into());
    }
    Ok(ProjectEdit::Create {
        name,
        repository: repository(repository_text),
        folders,
    })
}

/// A project made from the folder a session ran in, named after the folder.
pub(crate) fn from_folder(folder: &Path) -> ProjectEdit {
    ProjectEdit::Create {
        name: folder_name(folder),
        repository: None,
        folders: vec![folder.to_path_buf()],
    }
}

fn with_folders(project: &Project, folders: Vec<PathBuf>) -> ProjectEdit {
    ProjectEdit::Update {
        project: project.id.clone(),
        name: None,
        repository: None,
        folders: Some(folders),
        workers: None,
        new_session: None,
    }
}

pub(crate) fn add_folders(project: &Project, added: &[PathBuf]) -> Result<ProjectEdit, String> {
    let mut folders = project.folders.clone();
    let before = folders.len();
    folders.extend(added.iter().cloned());
    let folders = ox_desk_core::projects::dedup_folders(folders);
    if folders.len() == before {
        return Err(format!("{} already has that folder.", project.name));
    }
    Ok(with_folders(project, folders))
}

/// One update carrying what the person changed since `opened`, applied onto `current`, the
/// host's copy now; None when that changes nothing. Name and repository are sent only when
/// the person changed them, folders as `rebase_folders` merges them, and `workers` is
/// already merged onto the current rules by `workers::Form::rebase`.
#[cfg(test)]
pub(crate) fn changes(
    opened: &Project,
    current: &Project,
    name: &str,
    repository_text: &str,
    folders: Vec<PathBuf>,
    workers: Option<ox_desk_core::host_protocol::ProjectWorkers>,
) -> Result<Option<ProjectEdit>, String> {
    changes_with_sessions(
        opened,
        current,
        name,
        repository_text,
        folders,
        workers,
        None,
    )
}

/// Like `changes`, and also saves where new sessions of the project start when the
/// person changed it. `None` leaves the saved choice alone.
pub(crate) fn changes_with_sessions(
    opened: &Project,
    current: &Project,
    name: &str,
    repository_text: &str,
    folders: Vec<PathBuf>,
    workers: Option<ox_desk_core::host_protocol::ProjectWorkers>,
    new_session: Option<ox_desk_core::host_protocol::SessionStart>,
) -> Result<Option<ProjectEdit>, String> {
    let name = ox_desk_core::projects::name(name)?;
    let folders = rebase_folders(
        &opened.folders,
        &ox_desk_core::projects::dedup_folders(folders),
        &current.folders,
    );
    if folders.is_empty() {
        return Err("A project keeps at least one folder. Delete the project to remove it.".into());
    }
    let repository = repository(repository_text);
    let stored = current.workers.clone().unwrap_or_default();
    let edit = ProjectEdit::Update {
        project: current.id.clone(),
        name: (name != opened.name && name != current.name).then_some(name),
        repository: (repository != opened.repository && repository != current.repository)
            .then_some(repository),
        folders: (folders != current.folders).then_some(folders),
        workers: workers.filter(|w| *w != stored),
        // Only a change this person made: equal to what the editor opened is not
        // theirs to resend after another device changed it.
        new_session: new_session.filter(|start| {
            *start != opened.new_session.unwrap_or_default()
                && *start != current.new_session.unwrap_or_default()
        }),
    };
    Ok(match &edit {
        ProjectEdit::Update {
            name: None,
            repository: None,
            folders: None,
            workers: None,
            new_session: None,
            ..
        } => None,
        _ => Some(edit),
    })
}

pub(crate) fn pin(project: &Project, pinned: bool) -> ProjectEdit {
    ProjectEdit::Pin {
        project: project.id.clone(),
        pinned,
    }
}

/// Asks the host to repair its unreadable projects file.
pub(crate) fn repair() -> ProjectEdit {
    ProjectEdit::Repair {}
}

pub(crate) fn delete(project: &Project) -> ProjectEdit {
    ProjectEdit::Delete {
        project: project.id.clone(),
    }
}

/// How the folders of a project read in one line, with the host when there are several.
pub(crate) fn folders_label(project: &Project) -> String {
    project
        .folders
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
pub(crate) fn fixture(id: &str, folders: &[&str]) -> Project {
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

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::SessionStart;

    fn defined(projects: Vec<Project>) -> Defined {
        Defined {
            projects,
            ..Default::default()
        }
    }

    #[test]
    fn where_new_sessions_start_is_saved_only_when_it_changed() {
        let ox = fixture("ox", &["/w/ox"]);
        let mut current = ox.clone();
        current.new_session = None;
        let edit = changes_with_sessions(
            &ox,
            &current,
            "ox",
            "",
            current.folders.clone(),
            None,
            Some(SessionStart::Worktree),
        )
        .unwrap();
        assert!(matches!(
            edit,
            Some(ProjectEdit::Update {
                new_session: Some(SessionStart::Worktree),
                ..
            })
        ));
        // Unchanged is no edit at all.
        current.new_session = Some(SessionStart::Worktree);
        assert!(
            changes_with_sessions(
                &current,
                &current,
                "ox",
                "",
                current.folders.clone(),
                None,
                Some(SessionStart::Worktree),
            )
            .unwrap()
            .is_none()
        );
        // A value this editor opened with is not resent when another device moved it.
        let mut moved = current.clone();
        moved.new_session = None;
        assert!(
            changes_with_sessions(
                &current,
                &moved,
                "ox",
                "",
                current.folders.clone(),
                None,
                Some(SessionStart::Worktree),
            )
            .unwrap()
            .is_none()
        );
        let cleared = changes_with_sessions(
            &current,
            &current,
            "ox",
            "",
            current.folders.clone(),
            None,
            Some(SessionStart::Checkout),
        )
        .unwrap();
        assert!(matches!(
            cleared,
            Some(ProjectEdit::Update {
                new_session: Some(SessionStart::Checkout),
                ..
            })
        ));
    }

    #[test]
    fn a_project_with_several_folders_is_one_group_and_the_rest_is_recent() {
        let d = defined(vec![
            fixture("ox", &["/w/ox", "/w/ox-docs"]),
            fixture("notes", &["/w/notes"]),
        ]);
        let g = |cwd: &str| group(Some(&d), Path::new(cwd));
        assert_eq!(g("/w/ox"), Group::Project("ox".into()));
        assert_eq!(g("/w/ox/src"), Group::Project("ox".into()));
        assert_eq!(g("/w/ox-docs/x"), Group::Project("ox".into()));
        // A sibling that only shares a string prefix is not inside the folder.
        assert_eq!(g("/w/ox-background"), Group::Recent);
        assert_eq!(g("/w/notesy"), Group::Recent);
        assert_eq!(g("/home/me"), Group::Recent);
        assert_eq!(g("/home/me/.claude/codex-bridge"), Group::Recent);
        // A host without defined projects keeps one group per folder.
        assert_eq!(
            group(None, Path::new("/w/ox/src")),
            Group::Folder("/w/ox/src".into())
        );
        // A host that defines no project yet puts everything in Recent.
        assert_eq!(
            group(Some(&defined(vec![])), Path::new("/w/ox")),
            Group::Recent
        );
    }

    #[test]
    fn pinned_projects_lead_then_order_then_activity() {
        let rank = |name, pinned_at, order, active, newest| Rank {
            pinned_at,
            order,
            active,
            newest,
            name,
        };
        let mut list = [
            rank("old pin", Some(1), None, false, 0),
            rank("busy", None, None, false, 90),
            rank("active", None, None, true, 1),
            rank("new pin", Some(5), None, false, 0),
            rank("moved", None, Some(10), false, 0),
            rank("Alpha", None, None, false, 90),
        ];
        list.sort_by(compare);
        let names: Vec<_> = list.iter().map(|r| r.name).collect();
        assert_eq!(
            names,
            ["new pin", "old pin", "moved", "active", "Alpha", "busy"]
        );
    }

    #[test]
    fn rows_merge_across_hosts_by_repository_and_order_pinned_first() {
        let mut ox_laptop = fixture("a1", &["/w/ox"]);
        ox_laptop.name = "OX".into();
        ox_laptop.repository_id = Some("repo-ox".into());
        let mut ox_studio = fixture("b7", &["/src/ox", "/src/ox-docs"]);
        ox_studio.name = "ox (studio)".into();
        ox_studio.repository_id = Some("repo-ox".into());
        ox_studio.pinned_at = Some(20);
        let mut notes_laptop = fixture("a2", &["/w/notes"]);
        notes_laptop.name = "notes".into();
        let mut notes_studio = fixture("b8", &["/src/notes"]);
        notes_studio.name = "Notes".into();
        let mut zed = fixture("b9", &["/src/zed"]);
        zed.name = "zed".into();
        zed.pinned_at = Some(10);
        let rows = rows(vec![
            (Some("studio"), vec![ox_studio, notes_studio, zed]),
            (None, vec![ox_laptop, notes_laptop]),
        ]);
        let keys: Vec<_> = rows.iter().map(|r| r.key.clone()).collect();
        assert_eq!(
            keys,
            [
                RowKey::Repository("repo-ox".into()),
                RowKey::Host(Some("studio"), "b9".into()),
                RowKey::Host(None, "a2".into()),
                RowKey::Host(Some("studio"), "b8".into()),
            ]
        );
        // The merged row lists both hosts, the local one first, and its latest pin.
        assert_eq!(rows[0].members.len(), 2);
        assert_eq!(rows[0].members[0].0, None);
        assert_eq!(rows[0].name(), "OX");
        assert_eq!(rows[0].pinned_at(), Some(20));
    }

    #[test]
    fn the_sheet_starts_on_the_projects_default_route_when_the_host_offers_it() {
        use ox_desk_core::{host_protocol::ProjectWorkers, runtime::Runtime, store::Route};
        let session = Runtime::Claude.route(None);
        let rules = ProjectWorkers {
            default_route: Some(Route::CODEX_SUBSCRIPTION),
            max_per_parent: Some(2),
            ..Default::default()
        };
        let offered = [Route::CODEX_SUBSCRIPTION, session.clone()];
        assert_eq!(
            sheet_route(&session, Some((&rules, &offered))),
            Route::CODEX_SUBSCRIPTION
        );
        assert_eq!(
            sheet_route(&session, Some((&rules, &offered[1..]))),
            session
        );
        assert_eq!(sheet_route(&session, None), session);
        assert_eq!(
            guardrail_note(&rules).as_deref(),
            Some(
                "Project rules: 2 running at once per session. A worker you start here is not limited by them."
            )
        );
        assert_eq!(guardrail_note(&ProjectWorkers::default()), None);
    }

    #[test]
    fn a_listing_carries_the_hosts_sentence_and_what_it_can_do() {
        let directory: ox_desk_core::host_protocol::ProjectDirectory =
            serde_json::from_value(serde_json::json!({
                "checkouts": [], "routes": {"aliases": [], "runtimes": []},
                "projects_error": "projects.json is not valid JSON at line 3."
            }))
            .unwrap();
        let caps = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let broken = Defined::listed(
            Some(directory.clone()),
            &caps(&["projects", "projects_repair"]),
        );
        assert_eq!(
            broken.error.as_deref(),
            Some("projects.json is not valid JSON at line 3.")
        );
        assert!(broken.repair && !broken.scratch && !broken.worker_rules);
        // Without the capability the sentence is shown and no repair is offered.
        assert!(!Defined::listed(Some(directory), &caps(&["projects"])).repair);
        let empty = Defined::listed(None, &caps(&["scratch_threads", "project_worker_rules"]));
        assert!(empty.error.is_none() && empty.scratch && empty.worker_rules);
    }

    #[test]
    fn a_repair_runs_once_at_a_time_and_keeps_its_notes_until_dismissed() {
        let mut repair = Repair::default();
        assert!(repair.start());
        assert!(
            !repair.start(),
            "a second press while one is out sends nothing"
        );
        repair.finish(Err("The host could not write the file.".into()));
        assert_eq!(
            repair.error.as_deref(),
            Some("The host could not write the file.")
        );
        assert!(!repair.busy);
        assert!(repair.start());
        assert_eq!(repair.error, None, "a new attempt clears the old refusal");
        repair.finish(Ok(vec![
            "Kept a copy at projects.json.bak.".into(),
            "Dropped worker rules of OX: results was \"cloud\".".into(),
        ]));
        assert_eq!(repair.notes.len(), 2);
        repair.dismiss();
        assert_eq!(repair, Repair::default());
    }

    #[test]
    fn a_window_without_paired_hosts_offers_the_same_repair_and_keeps_its_notes() {
        // The sidebar of a computer with no paired hosts reads its own host's listing.
        let broken = Defined {
            error: Some("projects.json cannot be read.".into()),
            repair: true,
            ..Default::default()
        };
        let mut repair = Repair::default();
        let shown = notice(&broken, &repair).unwrap();
        assert!(shown.offer_repair && !shown.busy && shown.dismissable());
        assert!(repair.start());
        assert!(notice(&broken, &repair).unwrap().busy);
        repair.finish(Ok(vec![
            "Kept the old file as projects.json.broken.".into(),
        ]));
        // The re-read listing reads now: the sentence goes, the notes stay until dismissed.
        let fixed = Defined {
            repair: true,
            ..Default::default()
        };
        let after = notice(&fixed, &repair).unwrap();
        assert_eq!(after.sentence, None);
        assert!(!after.offer_repair && after.dismissable());
        assert_eq!(after.notes, ["Kept the old file as projects.json.broken."]);
        repair.dismiss();
        assert_eq!(notice(&fixed, &repair), None);
        // Dismissing the unreadable-file sentence hides that error until a different one arrives.
        let mut dismissed_repair = Repair::default();
        dismissed_repair.dismiss_notice(broken.error.clone());
        assert_eq!(notice(&broken, &dismissed_repair), None);
        let other = Defined {
            error: Some("projects.json has a different parse error.".into()),
            repair: true,
            ..Default::default()
        };
        assert!(notice(&other, &dismissed_repair).is_some());
        // A host without the capability shows its sentence and no action.
        let old = Defined {
            error: broken.error.clone(),
            ..Default::default()
        };
        let shown = notice(&old, &Repair::default()).unwrap();
        assert!(shown.sentence.is_some() && !shown.offer_repair);
    }

    #[test]
    fn an_answer_older_than_what_is_held_is_ignored() {
        let listing = |revision, ids: &[&str]| Defined {
            projects: ids.iter().map(|id| fixture(id, &["/w"])).collect(),
            revision,
            ..Default::default()
        };
        let mut held = Some(listing(Some(5), &["a", "b"]));
        // A listing that left the host before an edit arrives after its reply.
        assert!(!take_listing(&mut held, Some(listing(Some(4), &["a"]))));
        assert_eq!(held.as_ref().unwrap().projects.len(), 2);
        assert!(take_listing(&mut held, Some(listing(Some(6), &["a"]))));
        // An edit's reply older than the listing held is ignored too.
        let mut defined = held.unwrap();
        let old = Edited {
            projects: vec![],
            notes: vec![],
            revision: Some(5),
            ..Default::default()
        };
        assert!(!defined.take(&old));
        assert_eq!(defined.projects.len(), 1);
        let new = Edited {
            revision: Some(7),
            ..old
        };
        assert!(defined.take(&new));
        assert_eq!((defined.projects.len(), defined.revision), (0, Some(7)));
        // An older host sends no revisions: the newest answer wins.
        let mut legacy = Some(listing(None, &["a"]));
        assert!(take_listing(&mut legacy, Some(listing(None, &[]))));
        assert!(current(None, Some(1)) && current(Some(1), None));
    }

    #[test]
    fn a_stale_refusal_keeps_what_was_typed_and_moves_to_the_hosts_revision() {
        let ox = fixture("p1", &["/w/ox"]);
        let mut session = Session {
            opened: Some(ox.clone()),
            project: Some(ox.clone()),
            folders: vec!["/w/ox".into(), "/w/tools".into()],
            others: vec![ox.clone()],
            revision: Some(3),
        };
        assert!(Session::stale(STALE));
        assert!(!Session::stale("Give the project a name."));
        let mut renamed = ox.clone();
        renamed.name = "OX (phone)".into();
        session.reread(&Defined {
            projects: vec![renamed],
            revision: Some(4),
            ..Default::default()
        });
        assert_eq!(session.revision, Some(4));
        assert_eq!(session.folders, ["/w/ox", "/w/tools"].map(PathBuf::from));
        // The retry measures against what the person started from and applies onto the
        // host's copy: the phone's rename is kept, only this person's folder is added.
        assert_eq!(session.opened.as_ref(), Some(&ox));
        assert_eq!(session.project.as_ref().unwrap().name, "OX (phone)");
        let current = session.project.clone().unwrap();
        let retry = changes(&ox, &current, "p1", "", session.folders.clone(), None)
            .unwrap()
            .unwrap();
        assert!(matches!(
            retry,
            ProjectEdit::Update {
                name: None,
                folders: Some(_),
                ..
            }
        ));
        session.saved(&Edited {
            projects: vec![fixture("p1", &["/w/ox", "/w/tools"])],
            notes: vec![],
            revision: Some(5),
            ..Default::default()
        });
        assert_eq!(session.revision, Some(5));
        assert_eq!(session.project.unwrap().folders.len(), 2);
    }

    #[test]
    fn edits_to_one_host_go_in_order_with_each_new_revision() {
        let mut a = fixture("a", &["/w/a"]);
        let mut b = fixture("b", &["/w/b"]);
        a.repository_id = Some("same".into());
        b.repository_id = Some("same".into());
        // Two projects of one repository on one host share a Projects row.
        let rows = rows(vec![(None::<String>, vec![a.clone(), b.clone()])]);
        assert_eq!(rows.len(), 1);
        let mut host_revision = 7;
        let mut sent = Vec::new();
        let (last, refused) = in_order(vec![pin(&a, true), pin(&b, true)], Some(7), |_, rev| {
            sent.push(rev);
            if rev != Some(host_revision) {
                return Err(STALE);
            }
            host_revision += 1;
            Ok(Edited {
                revision: Some(host_revision),
                ..Default::default()
            })
        });
        assert_eq!(sent, [Some(7), Some(8)]);
        assert_eq!((last.unwrap().revision, refused), (Some(9), None));
        // A refusal stops the run and keeps the last answer that was saved.
        let (last, refused) = in_order(vec![pin(&a, false), pin(&b, false)], Some(1), |_, rev| {
            if rev == Some(1) {
                Ok(Edited {
                    revision: Some(2),
                    ..Default::default()
                })
            } else {
                Err("refused")
            }
        });
        assert_eq!(
            (last.unwrap().revision, refused),
            (Some(2), Some("refused"))
        );
    }

    #[test]
    fn a_retry_applies_this_persons_folder_changes_onto_the_hosts_folders() {
        let f = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        // Opened with [A]; B added here; another device added C.
        assert_eq!(
            rebase_folders(&f(&["/A"]), &f(&["/A", "/B"]), &f(&["/A", "/C"])),
            f(&["/A", "/C", "/B"])
        );
        // Opened with [A, B]; B removed here; another device added C.
        assert_eq!(
            rebase_folders(&f(&["/A", "/B"]), &f(&["/A"]), &f(&["/A", "/B", "/C"])),
            f(&["/A", "/C"])
        );
        // B removed here and by the other device as well: no error, nothing to send.
        assert_eq!(
            rebase_folders(&f(&["/A", "/B"]), &f(&["/A"]), &f(&["/A"])),
            f(&["/A"])
        );
        let mut opened = fixture("p1", &["/A", "/B"]);
        opened.name = "OX".into();
        let mut current = fixture("p1", &["/A"]);
        current.name = "OX (phone)".into();
        assert_eq!(
            changes(&opened, &current, "OX", "", f(&["/A"]), None),
            Ok(None),
            "neither the phone's rename nor its folder removal is undone"
        );
        let ProjectEdit::Update { folders, name, .. } =
            changes(&opened, &current, "OX", "", f(&["/A", "/B", "/D"]), None)
                .unwrap()
                .unwrap()
        else {
            panic!("an update")
        };
        assert_eq!((folders, name), (Some(f(&["/A", "/D"])), None));
        // Removing every folder the host still has is refused before anything is sent.
        assert!(changes(&opened, &current, "OX", "", f(&["/B"]), None).is_err());
    }

    #[test]
    fn a_standard_new_thread_prefers_a_worker_harness_then_falls_back_cleanly() {
        use ox_desk_core::{runtime::Runtime, store::Route};
        let codex = Route::CODEX_SUBSCRIPTION;
        let claude = Runtime::Claude.route(None);
        let api = Route::codex_api("fixture/demo".into());
        let start = |r: &Route| ThreadRoute::Start(r.clone());

        // The standard subscription wins over an API alias used last.
        assert_eq!(
            standard_thread_route(
                None,
                &[codex.clone(), claude.clone(), api.clone()],
                Some(&api),
                Some(&claude)
            ),
            start(&claude)
        );
        assert_eq!(
            standard_thread_route(None, std::slice::from_ref(&codex), Some(&api), None),
            start(&codex)
        );
        // An API-only host has no standard route; it still starts instead of
        // asking, using the route in use, then the last, then the first offered.
        assert_eq!(
            standard_thread_route(None, std::slice::from_ref(&api), Some(&api), None),
            start(&api)
        );
        let other = Route::codex_api("other".into());
        assert_eq!(
            standard_thread_route(None, &[api.clone(), other.clone()], None, Some(&api)),
            start(&api)
        );
        assert_eq!(
            standard_thread_route(None, &[api.clone(), other.clone()], None, None),
            start(&api)
        );
        // The host's stored default still leads, and a gone default still asks.
        assert_eq!(
            standard_thread_route(Some(&claude), &[codex.clone(), claude.clone()], None, None),
            start(&claude)
        );
        assert_eq!(
            standard_thread_route(Some(&api), std::slice::from_ref(&codex), None, None),
            ThreadRoute::Ask {
                unavailable: Some(api.clone())
            }
        );
        // A host that offers nothing still asks.
        assert_eq!(
            standard_thread_route(None, &[], None, None),
            ThreadRoute::Ask { unavailable: None }
        );
    }

    #[test]
    fn the_default_route_is_an_edit_and_is_read_from_listings_and_replies() {
        use ox_desk_core::{runtime::Runtime, store::Route};
        let claude = Runtime::Claude.route(None);
        let frame = |edit| {
            serde_json::to_value(ox_desk_core::host_protocol::Client::EditProject {
                id: "n".into(),
                edit,
                revision: Some(4),
            })
            .unwrap()
        };
        let set = frame(set_thread_route(Some(claude.clone())));
        assert_eq!(set["edit"]["type"], "new_thread_route");
        assert_eq!(set["edit"]["route"]["runtime"], "claude");
        assert_eq!(set["revision"], 4);
        assert!(frame(set_thread_route(None))["edit"]["route"].is_null());
        let directory: ox_desk_core::host_protocol::ProjectDirectory =
            serde_json::from_value(serde_json::json!({
                "checkouts": [], "routes": {"aliases": [], "runtimes": [{"runtime":"codex","subscription":true}]},
                "projects_revision": 4,
                "new_thread_route": {"runtime":"claude","billing":"subscription"}
            }))
            .unwrap();
        let caps = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let mut held = Defined::listed(Some(directory.clone()), &caps(&["new_thread_route"]));
        assert!(held.thread_default);
        assert_eq!(held.new_thread_route, Some(claude.clone()));
        // The default is unavailable here: Claude is not among the offered routes.
        assert_eq!(thread_routes(&held), [(Route::CODEX_SUBSCRIPTION, false)]);
        // A reply carries the value after the edit, cleared here.
        assert!(held.take(&Edited {
            revision: Some(5),
            ..Default::default()
        }));
        assert_eq!(held.new_thread_route, None);
        // Without the capability the setting is hidden and no default is read.
        let old = Defined::listed(Some(directory), &caps(&[]));
        assert!(!old.thread_default && old.new_thread_route.is_none());
    }

    #[test]
    fn rules_inherit_outward_field_by_field() {
        use ox_desk_core::host_protocol::{ProjectPlacement, ProjectWorkers};
        use ox_desk_core::store::Route;
        let mut outer = fixture("outer", &["/w"]);
        outer.workers = Some(ProjectWorkers {
            default_route: Some(Route::CODEX_SUBSCRIPTION),
            max_per_parent: Some(3),
            placement: Some(ProjectPlacement {
                os: Some("linux".into()),
                named: [("gpu".to_owned(), "studio".to_owned())].into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        let mut inner = fixture("inner", &["/w/ox"]);
        inner.workers = Some(ProjectWorkers {
            max_per_parent: Some(1),
            placement: Some(ProjectPlacement {
                default: Some("label:big".into()),
                named: [("gpu".to_owned(), "mini".to_owned())].into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        let projects = [outer, inner];
        let rules = effective_workers(&projects, Path::new("/w/ox/src")).unwrap();
        assert_eq!(rules.max_per_parent, Some(1));
        assert_eq!(rules.default_route, Some(Route::CODEX_SUBSCRIPTION));
        let placement = rules.placement.unwrap();
        assert_eq!(placement.default.as_deref(), Some("label:big"));
        assert_eq!(placement.os.as_deref(), Some("linux"));
        assert_eq!(placement.named["gpu"], "mini");
        assert_eq!(
            effective_workers(&projects, Path::new("/w/other"))
                .unwrap()
                .max_per_parent,
            Some(3)
        );
        assert_eq!(effective_workers(&projects, Path::new("/elsewhere")), None);
    }

    #[test]
    fn edits_carry_only_what_changed() {
        let mut ox = fixture("p1", &["/w/ox", "/w/ox-docs"]);
        ox.repository = Some("github.com/o/ox".into());
        assert_eq!(
            create(" OX ", " o/ox ", vec!["/w/ox".into(), "/w/ox".into()]),
            Ok(ProjectEdit::Create {
                name: "OX".into(),
                repository: Some("o/ox".into()),
                folders: vec!["/w/ox".into()],
            })
        );
        assert_eq!(
            create("OX", "", vec![]),
            Err("Add at least one folder.".into())
        );
        assert_eq!(
            create(" ", "", vec!["/w".into()]),
            Err("Give the project a name.".into())
        );
        assert_eq!(
            from_folder(Path::new("/w/scratch-1/")),
            ProjectEdit::Create {
                name: "scratch-1".into(),
                repository: None,
                folders: vec!["/w/scratch-1/".into()],
            }
        );
        let frame = |edit| {
            serde_json::to_value(ox_desk_core::host_protocol::Client::EditProject {
                id: "e".into(),
                edit,
                revision: None,
            })
            .unwrap()["edit"]
                .clone()
        };
        let edit = |name, repo, folders: &[&str]| {
            changes(
                &ox,
                &ox,
                name,
                repo,
                folders.iter().map(PathBuf::from).collect(),
                None,
            )
            .unwrap()
            .map(frame)
        };
        let both = ["/w/ox", "/w/ox-docs"];
        assert_eq!(
            edit("OX 2", "github.com/o/ox", &both),
            Some(serde_json::json!({"type":"update","project":"p1","name":"OX 2"}))
        );
        assert_eq!(
            edit("p1", "  ", &both),
            Some(serde_json::json!({"type":"update","project":"p1","repository":null}))
        );
        assert_eq!(
            edit("p1", "o/other", &both),
            Some(serde_json::json!({"type":"update","project":"p1","repository":"o/other"}))
        );
        assert_eq!(
            edit("p1", "github.com/o/ox", &["/w/ox-docs"]),
            Some(serde_json::json!({"type":"update","project":"p1","folders":["/w/ox-docs"]}))
        );
        assert_eq!(
            frame(add_folders(&ox, &["/w/ox".into(), "/w/tools".into()]).unwrap()),
            serde_json::json!({"type":"update","project":"p1","folders":["/w/ox","/w/ox-docs","/w/tools"]})
        );
        assert!(add_folders(&ox, &["/w/ox".into()]).is_err());
        assert_eq!(
            frame(pin(&ox, true)),
            serde_json::json!({"type":"pin","project":"p1","pinned":true})
        );
        assert_eq!(
            changes(&ox, &ox, "p1", "github.com/o/ox", ox.folders.clone(), None),
            Ok(None)
        );
        // Blank space around the repository and empty rules equal to none change nothing.
        assert_eq!(
            changes(
                &ox,
                &ox,
                " p1",
                " github.com/o/ox ",
                ox.folders.clone(),
                Some(Default::default())
            ),
            Ok(None)
        );
        assert_eq!(
            frame(
                changes(&ox, &ox, "OX", "", vec!["/w/ox".into()], None)
                    .unwrap()
                    .unwrap()
            ),
            serde_json::json!({"type":"update","project":"p1","name":"OX","repository":null,"folders":["/w/ox"]})
        );
        assert!(changes(&ox, &ox, "OX", "", vec![], None).is_err());
        assert_eq!(frame(repair()), serde_json::json!({"type":"repair"}));
        assert_eq!(
            frame(delete(&ox)),
            serde_json::json!({"type":"delete","project":"p1"})
        );
    }
}
