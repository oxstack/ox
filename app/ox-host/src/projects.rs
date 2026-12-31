//! Projects defined on this host, and the checkouts it keeps available across
//! sessions and restarts.
//!
//! `projects.json` in the state directory holds `{"version":2,"projects":[...]}`.
//! Earlier hosts wrote an array of paths; it reads as one project per path until
//! the first edit rewrites it. Fields a newer OX writes are kept through every edit.
//! The same file holds the host's default route for new threads (`new_thread_route`),
//! so it shares the projects' revision, lock and repair.
use ox_desk_core::{
    host_protocol::{Project, ProjectEdit, SessionStart},
    projects as rules,
    runtime::{Route, Runtime},
    state_file::write_json,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

mod repair;

const FILE: &str = "projects.json";
/// How a user gets past an unreadable projects file.
pub(crate) const REPAIR: &str =
    "Repair it from Projects on your phone or desktop, or run `ox host project repair`.";
const VERSION: u32 = 2;

/// One saved project and the fields this host does not know.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    project: Project,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Current {
    version: u32,
    /// Raised by every saved edit, so a client can tell its view is out of date.
    #[serde(default)]
    revision: u64,
    projects: Vec<Stored>,
    /// The route a new thread starts on; none leaves the choice to the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new_thread_route: Option<Route>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum OnDisk {
    /// The paths `ox host project add` registered before projects had names.
    Legacy(Vec<PathBuf>),
    Current(Current),
}
impl<'de> Deserialize<'de> for OnDisk {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = Value::deserialize(d)?;
        if value.is_array() {
            serde_json::from_value(value).map(OnDisk::Legacy)
        } else {
            serde_json::from_value(value).map(OnDisk::Current)
        }
        .map_err(D::Error::custom)
    }
}
impl OnDisk {
    /// The saved form. `resolve` reads each legacy folder's `origin` remote, which runs
    /// git, so only a listing or the first save asks for it, never the engine thread.
    fn into_current(self, resolve: bool) -> Current {
        match self {
            OnDisk::Current(mut current) => {
                current.version = current.version.max(VERSION);
                for stored in &mut current.projects {
                    stored.project.yolo_grant_folders.clear();
                    stored.project.repo_actions.clear();
                    stored.project.worktree_hooks = None;
                }
                current
            }
            OnDisk::Legacy(paths) => Current {
                version: VERSION,
                revision: 0,
                projects: rules::dedup_folders(paths)
                    .into_iter()
                    .map(|path| Stored {
                        project: legacy(path, resolve),
                        extra: Map::new(),
                    })
                    .collect(),
                new_thread_route: None,
                extra: Map::new(),
            },
        }
    }
}

/// A registered path from before projects had names. The id depends only on the path,
/// so it stays the same on every read until an edit saves it.
fn legacy(path: PathBuf, resolve: bool) -> Project {
    let mut digest = Sha256::new();
    digest.update(b"ox-project-v1\0");
    digest.update(path.as_os_str().as_encoded_bytes());
    let id = format!("{:x}", digest.finalize())[..32].to_owned();
    let repository = (resolve && path.is_dir())
        .then(|| ox_host_service::checkout::origin_repository(&path))
        .flatten();
    Project {
        id,
        name: rules::folder_name(&path),
        repository_id: repository.as_ref().map(|r| r.id.clone()),
        repository: repository.map(|r| r.display),
        folders: vec![path],
        pinned_at: None,
        workers: None,
        new_session: None,
        yolo_grant_folders: Vec::new(),
        repo_actions: Vec::new(),
        worktree_hooks: None,
    }
}

fn unreadable(path: &Path, e: io::Error) -> io::Error {
    // serde_json reports a truncated file as an unexpected end of file.
    if matches!(
        e.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    ) {
        io::Error::other(format!("OX cannot read {}: {e}. {REPAIR}", path.display()))
    } else {
        e
    }
}

/// Parses the file's bytes and checks the rules every saved set of projects keeps.
fn parse(path: &Path, bytes: &[u8], resolve: bool) -> io::Result<Current> {
    let disk: OnDisk = serde_json::from_slice(bytes).map_err(|e| unreadable(path, e.into()))?;
    let current = disk.into_current(resolve);
    let projects: Vec<_> = current.projects.iter().map(|s| s.project.clone()).collect();
    // A saved worker rule the edit path would refuse (a time limit of 0, say) must not
    // pass as a healthy file: the launch that reads it would fail, and repair would
    // leave it alone.
    rules::validate(&projects)
        .and_then(|()| {
            projects.iter().try_for_each(|p| match &p.workers {
                Some(w) => rules::validate_workers(w).map_err(|e| format!("{}: {e}", p.name)),
                None => Ok(()),
            })
        })
        .and_then(|()| {
            current
                .new_thread_route
                .as_ref()
                .map_or(Ok(()), rules::validate_thread_route)
                .map_err(|e| format!("the default route for new threads: {e}"))
        })
        .map_err(|e| io::Error::other(format!("OX cannot use {}: {e} {REPAIR}", path.display())))?;
    Ok(current)
}

/// The saved projects and the file's revision.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    pub projects: Vec<Project>,
    pub revision: u64,
    pub new_thread_route: Option<Route>,
}

fn snapshot(current: &Current) -> Snapshot {
    Snapshot {
        projects: current.projects.iter().map(|s| s.project.clone()).collect(),
        revision: current.revision,
        new_thread_route: current.new_thread_route.clone(),
    }
}

/// The projects defined on this host. A file OX cannot read or use is an error.
pub(crate) fn read(dir: &Path) -> io::Result<Vec<Project>> {
    load(dir).map(|s| s.projects)
}

/// The projects and revision, without running git. Kept in memory until the file is
/// replaced or changed (its device, inode, size and modification time), so the engine
/// may ask on every launch and status without reading the file again.
pub(crate) fn load(dir: &Path) -> io::Result<Snapshot> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Mutex, OnceLock};
    type Key = (u64, u64, u64, i64, i64);
    type Cache = std::collections::HashMap<PathBuf, (Key, Result<Snapshot, String>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let path = dir.join(FILE);
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
        Err(e) => return Err(e),
    };
    let key = (
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
    );
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, hit)) = cache.lock().unwrap().get(&path)
        && *k == key
    {
        return hit.clone().map_err(io::Error::other);
    }
    let result = match fs::read(&path) {
        Ok(bytes) => parse(&path, &bytes, false).map(|c| snapshot(&c)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
        Err(e) => return Err(e),
    }
    .map_err(|e| e.to_string());
    cache.lock().unwrap().insert(path, (key, result.clone()));
    result.map_err(io::Error::other)
}

/// `load` with each legacy folder's repository read from git. For a listing, off the
/// engine thread.
fn load_resolved(dir: &Path) -> io::Result<Snapshot> {
    let path = dir.join(FILE);
    match fs::read(&path) {
        Ok(bytes) => parse(&path, &bytes, true).map(|c| snapshot(&c)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
        Err(e) => Err(e),
    }
}

/// Fills each project's `yolo_grant_folders`, `repo_actions`, and `worktree_hooks`.
pub(crate) fn annotate(
    config: &crate::runtime::RuntimeConfig,
    state_dir: &Path,
    projects: &mut [Project],
) {
    if projects.is_empty() {
        return;
    }
    let granted = config.yolo_grant_projects().unwrap_or_default();
    annotate_with(&granted, projects);
    for p in projects.iter_mut() {
        if let Some(first) = p.folders.first() {
            let (actions, hooks) =
                crate::repo_config::project_views(first, state_dir, config.codex_home.as_deref());
            p.repo_actions = actions;
            p.worktree_hooks = hooks;
        } else {
            p.repo_actions.clear();
            p.worktree_hooks = None;
        }
    }
}

fn annotate_with(granted: &[PathBuf], projects: &mut [Project]) {
    if granted.is_empty() {
        for p in projects {
            p.yolo_grant_folders.clear();
        }
        return;
    }
    let granted: Vec<(&PathBuf, Option<PathBuf>)> =
        granted.iter().map(|g| (g, g.canonicalize().ok())).collect();
    for p in projects {
        p.yolo_grant_folders = granted
            .iter()
            .filter(|(g, canonical)| {
                [Some(g.as_path()), canonical.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|g| rules::owner(std::slice::from_ref(p), g).is_some())
            })
            .map(|(g, _)| (*g).clone())
            .collect();
    }
}

/// What a saved edit reports.
#[derive(Debug)]
pub(crate) struct Saved {
    /// The project created or changed; None after a delete or a repair.
    pub changed: Option<String>,
    pub projects: Vec<Project>,
    /// Sentences a repair reports. Empty for every other edit.
    pub notes: Vec<String>,
    pub revision: u64,
    pub new_thread_route: Option<Route>,
}

/// The refusal for an edit made against an older view of the projects.
pub(crate) const STALE: &str = "Projects changed on the host. Refresh and try again.";

/// Runs `change` on the saved projects under the file lock every writer takes, and saves
/// the result with the next revision when it returns true. Nothing is written otherwise.
fn locked<R>(
    dir: &Path,
    change: impl FnOnce(&mut Current) -> io::Result<(bool, R)>,
) -> io::Result<(R, Snapshot)> {
    let path = dir.join(FILE);
    fs::create_dir_all(dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut current = match fs::read(&path) {
        Ok(bytes) => parse(&path, &bytes, true)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Current {
            version: VERSION,
            revision: 0,
            projects: Vec::new(),
            new_thread_route: None,
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    let (write, result) = change(&mut current)?;
    if write {
        current.revision += 1;
        write_json(
            &path,
            &OnDisk::Current(Current {
                version: current.version,
                revision: current.revision,
                projects: current.projects.clone(),
                new_thread_route: current.new_thread_route.clone(),
                extra: current.extra.clone(),
            }),
        )?;
    }
    Ok((result, snapshot(&current)))
}

/// Applies an edit and saves it. Returns the project created or changed and every project.
#[cfg(test)]
pub(crate) fn edit(dir: &Path, edit: ProjectEdit) -> io::Result<(Option<String>, Vec<Project>)> {
    edit_at(dir, edit, None, &|_| Ok(true)).map(|s| (s.changed, s.projects))
}

/// Whether this host can run a runtime, asked before a new-thread route is saved.
pub(crate) type Runnable<'a> = &'a dyn Fn(Runtime) -> io::Result<bool>;

/// Refuses a new-thread route of a shape no session opens, or on a runtime this host
/// cannot run.
fn check_thread_route(route: &Route, runnable: Runnable) -> io::Result<()> {
    rules::validate_thread_route(route).map_err(io::Error::other)?;
    if !runnable(route.runtime)? {
        return Err(io::Error::other(format!(
            "{} is not installed on this host, so a new thread cannot start on it.",
            route.runtime.name()
        )));
    }
    Ok(())
}

/// Applies an edit made against `revision`, when given, and saves it.
pub(crate) fn edit_at(
    dir: &Path,
    edit: ProjectEdit,
    revision: Option<u64>,
    runnable: Runnable,
) -> io::Result<Saved> {
    match &edit {
        ProjectEdit::Repair {} => return repair::repair(dir),
        ProjectEdit::NewThreadRoute { route: Some(route) } => check_thread_route(route, runnable)?,
        _ => {}
    }
    edit_from(dir, revision, move |_| Ok(Some(edit)))
}

/// Builds an edit from the projects as saved, under the file lock, and applies it. So a
/// change read from the projects and written back cannot undo a concurrent edit.
pub(crate) fn edit_from(
    dir: &Path,
    revision: Option<u64>,
    build: impl FnOnce(&[Project]) -> io::Result<Option<ProjectEdit>>,
) -> io::Result<Saved> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let (changed, snapshot) = locked(dir, |current| {
        if revision.is_some_and(|r| r != current.revision) {
            return Err(io::Error::other(STALE));
        }
        let projects: Vec<_> = current.projects.iter().map(|s| s.project.clone()).collect();
        let Some(edit) = build(&projects)? else {
            return Ok((false, None));
        };
        let changed = apply(current, edit, now, || {
            uuid::Uuid::new_v4().simple().to_string()
        })
        .map_err(io::Error::other)?;
        Ok((true, changed))
    })?;
    Ok(Saved {
        changed,
        projects: snapshot.projects,
        notes: Vec::new(),
        revision: snapshot.revision,
        new_thread_route: snapshot.new_thread_route,
    })
}

fn folder(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "{} is not an absolute path on this host.",
            path.display()
        ));
    }
    path.canonicalize()
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| format!("{} is not a folder on this host.", path.display()))
}

fn repository(typed: &str) -> Result<ox_host_service::checkout::Repository, String> {
    ox_host_service::checkout::repository(typed).ok_or_else(|| {
        format!("OX cannot read {typed} as a repository. Use owner/repo or a Git URL.")
    })
}

fn apply(
    current: &mut Current,
    edit: ProjectEdit,
    now: u64,
    new_id: impl FnOnce() -> String,
) -> Result<Option<String>, String> {
    let Current {
        projects,
        new_thread_route,
        ..
    } = current;
    let position = |projects: &[Stored], id: &str| {
        projects
            .iter()
            .position(|s| s.project.id == id)
            .ok_or_else(|| "That project no longer exists on this host.".to_owned())
    };
    let changed = match edit {
        ProjectEdit::Create {
            name,
            repository: typed,
            folders,
        } => {
            let name = rules::name(&name)?;
            let folders = rules::dedup_folders(
                folders
                    .iter()
                    .map(|f| folder(f))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            let Some(first) = folders.first() else {
                return Err("Choose at least one folder for the project.".into());
            };
            let repository = match typed.as_deref().map(str::trim) {
                Some(typed) if !typed.is_empty() => Some(repository(typed)?),
                _ => ox_host_service::checkout::origin_repository(first),
            };
            let id = new_id();
            projects.push(Stored {
                project: Project {
                    id: id.clone(),
                    name,
                    repository_id: repository.as_ref().map(|r| r.id.clone()),
                    repository: repository.map(|r| r.display),
                    folders,
                    pinned_at: None,
                    workers: None,
                    new_session: None,
                    yolo_grant_folders: Vec::new(),
                    repo_actions: Vec::new(),
                    worktree_hooks: None,
                },
                extra: Map::new(),
            });
            Some(id)
        }
        ProjectEdit::Update {
            project,
            name,
            repository: typed,
            folders,
            workers,
            new_session,
        } => {
            let at = position(projects, &project)?;
            let p = &mut projects[at].project;
            if let Some(name) = name {
                p.name = rules::name(&name)?;
            }
            // The shown repository sent back unchanged keeps what was saved: it is not
            // read again, so an identity its display cannot express is never lost.
            let unchanged = typed.as_ref().is_some_and(|t| {
                t.as_deref().map(str::trim).filter(|t| !t.is_empty()) == p.repository.as_deref()
                    && p.repository.is_some()
            });
            if let Some(typed) = typed.filter(|_| !unchanged) {
                let resolved = match typed.as_deref().map(str::trim) {
                    Some(typed) if !typed.is_empty() => Some(repository(typed)?),
                    _ => None,
                };
                p.repository_id = resolved.as_ref().map(|r| r.id.clone());
                p.repository = resolved.map(|r| r.display);
            }
            if let Some(folders) = folders {
                // A folder the project already has is kept as saved, even if it is gone.
                let folders = folders
                    .iter()
                    .map(|f| {
                        if p.folders.contains(f) {
                            Ok(f.clone())
                        } else {
                            folder(f)
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                p.folders = rules::dedup_folders(folders);
                if p.folders.is_empty() {
                    return Err(format!(
                        "{} needs at least one folder. Delete the project to remove it.",
                        p.name
                    ));
                }
            }
            if let Some(start) = new_session {
                // `checkout` is the default, so it is stored as none.
                p.new_session = (start != SessionStart::Checkout).then_some(start);
            }
            if let Some(workers) = workers {
                rules::validate_workers(&workers)?;
                // An empty set of rules is the same as none, and is stored as none.
                p.workers = (workers != Default::default()).then_some(workers);
            }
            Some(project)
        }
        ProjectEdit::Pin { project, pinned } => {
            let at = position(projects, &project)?;
            let p = &mut projects[at].project;
            if pinned {
                p.pinned_at.get_or_insert(now);
            } else {
                p.pinned_at = None;
            }
            Some(project)
        }
        ProjectEdit::Delete { project } => {
            let at = position(projects, &project)?;
            projects.remove(at);
            None
        }
        // Handled by `edit_at` before the file is read.
        ProjectEdit::Repair {} => None,
        // `edit_at` checked that this host runs it; the shape is checked again here
        // for edits built under the lock.
        ProjectEdit::NewThreadRoute { route } => {
            if let Some(route) = &route {
                rules::validate_thread_route(route)?;
            }
            *new_thread_route = route;
            None
        }
    };
    let all: Vec<_> = projects.iter().map(|s| s.project.clone()).collect();
    rules::validate(&all)?;
    Ok(changed)
}

/// Existing operator registrations and workspace history, plus scopes known to the engine.
pub(crate) fn known(
    config: &crate::runtime::RuntimeConfig,
    state_dir: &Path,
    scopes: BTreeSet<PathBuf>,
) -> Vec<PathBuf> {
    with_projects(config, &read(state_dir).unwrap_or_default(), scopes)
}

fn with_projects(
    config: &crate::runtime::RuntimeConfig,
    projects: &[Project],
    mut scopes: BTreeSet<PathBuf>,
) -> Vec<PathBuf> {
    scopes.extend(config.projects());
    scopes.extend(
        projects
            .iter()
            .flat_map(|p| p.folders.iter())
            .filter(|p| p.is_dir())
            .cloned(),
    );
    scopes.into_iter().collect()
}

/// The checkouts for a project query, without the defined projects.
pub(crate) fn directory(
    config: &crate::runtime::RuntimeConfig,
    state_dir: &Path,
    scopes: BTreeSet<PathBuf>,
    checkout: Option<&Path>,
) -> ox_desk_core::host_protocol::ProjectDirectory {
    let projects = read(state_dir).unwrap_or_default();
    build(config, &projects, scopes, checkout)
}

/// The whole directory for `ProjectQuery::List`, and why the defined projects are missing
/// from it when the file cannot be read.
pub(crate) fn listing(
    config: &crate::runtime::RuntimeConfig,
    state_dir: &Path,
    scopes: BTreeSet<PathBuf>,
) -> (ox_desk_core::host_protocol::ProjectDirectory, Vec<String>) {
    let (snapshot, errors) = match load_resolved(state_dir) {
        Ok(snapshot) => (Some(snapshot), Vec::new()),
        Err(e) => (None, vec![e.to_string()]),
    };
    let revision = snapshot.as_ref().map(|s| s.revision);
    let new_thread_route = snapshot.as_ref().and_then(|s| s.new_thread_route.clone());
    let mut projects = snapshot.map(|s| s.projects).unwrap_or_default();
    let mut directory = build(config, &projects, scopes, None);
    annotate(config, state_dir, &mut projects);
    directory.projects = projects;
    directory.projects_error = errors.first().cloned();
    directory.projects_revision = revision;
    directory.new_thread_route = new_thread_route;
    (directory, errors)
}

fn build(
    config: &crate::runtime::RuntimeConfig,
    projects: &[Project],
    scopes: BTreeSet<PathBuf>,
    checkout: Option<&Path>,
) -> ox_desk_core::host_protocol::ProjectDirectory {
    use ox_desk_core::host_protocol::{ProjectCheckout, ProjectDirectory};
    let checkouts = with_projects(config, projects, scopes)
        .into_iter()
        .filter(|path| checkout.is_none_or(|selected| selected == path) && path.is_dir())
        .map(|path| {
            let repository = ox_host_service::checkout::repository_id(&path);
            ProjectCheckout { path, repository }
        })
        .collect();
    let installed = config.installed_runtimes();
    let routes = config
        .prepare()
        .map(|p| {
            p.routes
                .into_iter()
                .filter(|r| installed.contains(&r.runtime))
                .collect()
        })
        .unwrap_or_default();
    ProjectDirectory {
        checkouts,
        routes,
        projects: Vec::new(),
        projects_error: None,
        projects_revision: None,
        new_thread_route: None,
    }
}

/// The fields of `ProjectEdit::Update`; each one left at None stays as it is.
#[derive(Default)]
struct Change {
    name: Option<String>,
    repository: Option<Option<String>>,
    folders: Option<Vec<PathBuf>>,
    workers: Option<ox_desk_core::host_protocol::ProjectWorkers>,
    new_session: Option<SessionStart>,
}
fn update(project: impl Into<String>, change: Change) -> ProjectEdit {
    let Change {
        name,
        repository,
        folders,
        workers,
        new_session,
    } = change;
    ProjectEdit::Update {
        project: project.into(),
        name,
        repository,
        folders,
        workers,
        new_session,
    }
}

const USAGE: &str = "Usage: ox host project [list [--long|--json]]
  list                              print every project folder, one path per line
  list --long | show [PROJECT]      show the projects with names, ids and repositories
  list --json                       the projects as JSON
  create NAME [--repo REPO] PATH... define a project with one or more folders
  add PATH                          define a project for one folder, named after it,
                                    then print every project folder as list does
  remove PATH                       take a folder out of its project; a project left
                                    without folders is deleted. Prints as list does
  rename PROJECT NAME
  add-folder PROJECT PATH...
  remove-folder PROJECT PATH...
  set-repo PROJECT REPO|--clear     REPO is owner/repo (GitHub) or a Git URL
  new-session PROJECT checkout|worktree
                                    where a new session starts: the project's own
                                    folder, or a Git worktree made for that session
  pin PROJECT | unpin PROJECT
  delete PROJECT                    forget the project; files and sessions stay
  repair                            make an unreadable projects file usable again;
                                    the old file is kept beside it
  workers PROJECT [show|--json]     show the project's worker rules
  workers PROJECT set KEY VALUE     set one worker rule
  workers PROJECT unset KEY         remove one; unset placement removes every
                                    placement rule
  new-thread-route [show]           the route a new thread starts on, from any phone
                                    or desktop paired with this host
  new-thread-route set ROUTE        set it: codex, claude, antigravity, codex:ALIAS,
                                    claude:ALIAS or opencode:ALIAS
  new-thread-route unset            no default: a new thread uses the route last
                                    used on that device, or asks
Worker rule keys: placement.default HOST, placement.os OS, placement.NAME HOST,
results branch|ref|direct, result_max_age_days DAYS, default_route ROUTE,
default_max_minutes 1-10080, and the guardrails, which bind workers an agent
starts and never a worker you start from OX: allowed_routes ROUTE[,ROUTE...],
max_permission read|write|classifier|yolo, max_per_parent N, plus
approvals parent|operator, parent_read_commands true|false and yolo_grant true|false.
ROUTE is codex, claude,
antigravity, codex:ALIAS, claude:ALIAS or opencode:ALIAS. yolo_grant true runs
the workers and handoffs of every session in the project's folders without
permission prompts.
PROJECT is a project's id or its name. Without --repo, create reads the first
folder's origin remote. A session belongs to the project whose folder contains
its working directory most closely.";

fn absolute(path: &str) -> io::Result<PathBuf> {
    std::path::absolute(path)
}

/// An edit built from the projects as saved, under the file lock.
type Build<'a> = Box<dyn FnOnce(&[Project]) -> io::Result<Option<ProjectEdit>> + 'a>;

pub(crate) fn cli(dir: &Path, args: &[String]) -> io::Result<()> {
    cli_with(dir, args, &|runtime| {
        Ok(crate::runtime::RuntimeConfig::discover()?.installed(runtime))
    })
}

/// The default route for new threads, as `new-thread-route show` prints it.
fn thread_route_line(route: Option<&Route>) -> String {
    match route {
        Some(route) => format!("{}  {}\n", rules::route_text(route), route.label()),
        None => {
            "Not set. A new thread uses the route last used on that device, or asks.\n".to_owned()
        }
    }
}

fn cli_with(dir: &Path, args: &[String], runnable: Runnable) -> io::Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["new-thread-route", rest @ ..] = args.as_slice() {
        let edit = match rest {
            [] | ["show"] => {
                print!(
                    "{}",
                    thread_route_line(load(dir)?.new_thread_route.as_ref())
                );
                return Ok(());
            }
            ["set", route] => ProjectEdit::NewThreadRoute {
                route: Some(rules::parse_thread_route(route).map_err(io::Error::other)?),
            },
            ["unset"] => ProjectEdit::NewThreadRoute { route: None },
            _ => return Err(io::Error::other(USAGE)),
        };
        let saved = edit_at(dir, edit, None, runnable)?;
        print!("{}", thread_route_line(saved.new_thread_route.as_ref()));
        return Ok(());
    }
    let find = |projects: &[Project], key: &str| -> io::Result<Project> {
        rules::find(projects, key)
            .cloned()
            .map_err(io::Error::other)
    };
    // The project whose worker rules are printed after the edit, if any.
    let mut workers_of: Option<String> = None;
    // `add` and `remove` print the folder list, as they always have.
    let mut paths_only = false;
    let build: Build = match args.as_slice() {
        [] | ["list"] => {
            print!("{}", registered(&read(dir)?));
            return Ok(());
        }
        ["list", "--long"] | ["show"] => {
            print!("{}", summary(&read(dir)?));
            return Ok(());
        }
        ["show", project] => {
            let p = find(&read(dir)?, project)?;
            print!("{}", summary(std::slice::from_ref(&p)));
            print!("{}", crate::project_workers::show(p.workers.as_ref()));
            return Ok(());
        }
        ["list", "--json"] => {
            println!("{}", serde_json::to_string_pretty(&read(dir)?)?);
            return Ok(());
        }
        [flag] if matches!(*flag, "-h" | "--help") => {
            println!("{USAGE}");
            return Ok(());
        }
        ["repair"] => {
            let saved = repair::repair(dir)?;
            for note in &saved.notes {
                println!("{note}");
            }
            if saved.notes.is_empty() {
                println!("The projects file is readable. Nothing to repair.");
            }
            print!("{}", summary(&saved.projects));
            return Ok(());
        }
        ["add", path] => {
            paths_only = true;
            let path = folder(&absolute(path)?).map_err(io::Error::other)?;
            Box::new(move |projects| {
                Ok(
                    (!projects.iter().any(|p| p.folders.contains(&path))).then(|| {
                        ProjectEdit::Create {
                            name: rules::folder_name(&path),
                            repository: None,
                            folders: vec![path],
                        }
                    }),
                )
            })
        }
        ["remove", path] => {
            paths_only = true;
            let path = absolute(path)?;
            let path = path.canonicalize().unwrap_or(path);
            Box::new(move |projects| {
                Ok(projects
                    .iter()
                    .find(|p| p.folders.contains(&path))
                    .map(|p| {
                        if p.folders.len() == 1 {
                            ProjectEdit::Delete {
                                project: p.id.clone(),
                            }
                        } else {
                            update(
                                p.id.clone(),
                                Change {
                                    folders: Some(
                                        p.folders.iter().filter(|f| **f != path).cloned().collect(),
                                    ),
                                    ..Change::default()
                                },
                            )
                        }
                    }))
            })
        }
        ["create", name, rest @ ..] => {
            let (repository, paths) = match rest {
                ["--repo", repo, paths @ ..] => (Some(repo.to_string()), paths),
                paths => (None, paths),
            };
            if paths.is_empty() || paths.iter().any(|p| p.starts_with('-')) {
                return Err(io::Error::other(USAGE));
            }
            let edit = ProjectEdit::Create {
                name: name.to_string(),
                repository,
                folders: paths
                    .iter()
                    .map(|p| absolute(p))
                    .collect::<io::Result<_>>()?,
            };
            Box::new(move |_| Ok(Some(edit)))
        }
        ["rename", project, name] => Box::new(move |projects| {
            Ok(Some(update(
                find(projects, project)?.id,
                Change {
                    name: Some(name.to_string()),
                    ..Change::default()
                },
            )))
        }),
        ["add-folder" | "remove-folder", project, paths @ ..] if !paths.is_empty() => {
            let adding = args[0] == "add-folder";
            let paths = paths
                .iter()
                .map(|p| absolute(p))
                .collect::<io::Result<Vec<_>>>()?;
            Box::new(move |projects| {
                let p = find(projects, project)?;
                let folders = if adding {
                    p.folders.iter().cloned().chain(paths).collect()
                } else {
                    let paths: Vec<_> = paths
                        .into_iter()
                        .map(|p| p.canonicalize().unwrap_or(p))
                        .collect();
                    p.folders
                        .iter()
                        .filter(|f| !paths.contains(f))
                        .cloned()
                        .collect()
                };
                Ok(Some(update(
                    p.id,
                    Change {
                        folders: Some(folders),
                        ..Change::default()
                    },
                )))
            })
        }
        ["set-repo", project, repo] => Box::new(move |projects| {
            Ok(Some(update(
                find(projects, project)?.id,
                Change {
                    repository: Some((*repo != "--clear").then(|| repo.to_string())),
                    ..Change::default()
                },
            )))
        }),
        ["new-session", project, start] => {
            let start = match *start {
                "checkout" => SessionStart::Checkout,
                "worktree" => SessionStart::Worktree,
                other => {
                    return Err(io::Error::other(format!(
                        "Choose checkout or worktree, not {other}."
                    )));
                }
            };
            let id = find(&read(dir)?, project)?.id;
            let saved = edit_at(
                dir,
                update(
                    id,
                    Change {
                        new_session: Some(start),
                        ..Change::default()
                    },
                ),
                None,
                runnable,
            )?;
            for p in saved
                .projects
                .iter()
                .filter(|p| p.name == *project || p.id == *project)
            {
                print!("{}", summary(std::slice::from_ref(p)));
            }
            return Ok(());
        }
        [action @ ("pin" | "unpin"), project] => Box::new(move |projects| {
            Ok(Some(ProjectEdit::Pin {
                project: find(projects, project)?.id,
                pinned: *action == "pin",
            }))
        }),
        ["delete", project] => Box::new(move |projects| {
            Ok(Some(ProjectEdit::Delete {
                project: find(projects, project)?.id,
            }))
        }),
        ["workers", project, rest @ ..] => {
            if let [] | ["show"] | ["--json"] | ["show", "--json"] = rest {
                let p = find(&read(dir)?, project)?;
                if rest.contains(&"--json") {
                    let workers = p.workers.clone().unwrap_or_default();
                    println!("{}", serde_json::to_string_pretty(&workers)?);
                } else {
                    print!("{}", crate::project_workers::show(p.workers.as_ref()));
                }
                return Ok(());
            }
            let change = match rest {
                ["set", key, value] => (*key, Some(*value)),
                ["unset", key] => (*key, None),
                _ => return Err(io::Error::other(USAGE)),
            };
            workers_of = Some(project.to_string());
            Box::new(move |projects| {
                let p = find(projects, project)?;
                let mut workers = p.workers.clone().unwrap_or_default();
                match change {
                    (key, Some(value)) => crate::project_workers::set(&mut workers, key, value),
                    (key, None) => crate::project_workers::unset(&mut workers, key),
                }
                .map_err(io::Error::other)?;
                Ok(Some(update(
                    p.id,
                    Change {
                        workers: Some(workers),
                        ..Change::default()
                    },
                )))
            })
        }
        _ => return Err(io::Error::other(USAGE)),
    };
    let saved = edit_from(dir, None, build)?;
    match workers_of {
        Some(project) => {
            let p = find(&saved.projects, &project).or_else(|_| {
                saved
                    .changed
                    .as_deref()
                    .map_or(Err(io::Error::other(USAGE)), |id| find(&saved.projects, id))
            })?;
            print!("{}", crate::project_workers::show(p.workers.as_ref()));
        }
        None if paths_only => print!("{}", registered(&saved.projects)),
        None => print!("{}", summary(&saved.projects)),
    }
    Ok(())
}

/// What `ox host project`, `list`, `add` and `remove` have always printed: every
/// registered folder, absolute, one per line, sorted, whether or not it still exists.
fn registered(projects: &[Project]) -> String {
    projects
        .iter()
        .flat_map(|p| p.folders.iter())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|f| format!("{}\n", f.display()))
        .collect()
}

fn summary(projects: &[Project]) -> String {
    let mut out = String::new();
    for p in projects {
        out.push_str(&format!("{}  {}", p.name, p.id));
        if p.pinned_at.is_some() {
            out.push_str("  pinned");
        }
        out.push('\n');
        if p.new_session == Some(SessionStart::Worktree) {
            out.push_str("  new sessions in a worktree\n");
        }
        if let Some(repository) = &p.repository {
            out.push_str(&format!("  repository {repository}\n"));
        }
        for folder in &p.folders {
            out.push_str(&format!("  {}\n", folder.display()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        (root, path)
    }
    fn mkdir(root: &Path, name: &str) -> PathBuf {
        let p = root.join(name);
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn create(name: &str, folders: &[&Path]) -> ProjectEdit {
        ProjectEdit::Create {
            name: name.into(),
            repository: None,
            folders: folders.iter().map(|f| f.to_path_buf()).collect(),
        }
    }
    fn raw(state: &Path) -> Value {
        serde_json::from_slice(&fs::read(state.join(FILE)).unwrap()).unwrap()
    }

    #[test]
    fn a_legacy_list_reads_as_projects_with_stable_ids_until_an_edit_saves_them() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let gone = root.join("gone");
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!([ox, gone])).unwrap(),
        )
        .unwrap();
        let first = read(&state).unwrap();
        assert_eq!(first, read(&state).unwrap(), "ids are stable across reads");
        let [a, b] = first.as_slice() else {
            panic!("one project per path")
        };
        assert_eq!((a.name.as_str(), &a.folders), ("ox", &vec![ox.clone()]));
        assert_eq!(b.name, "gone");
        assert_ne!(a.id, b.id);
        assert_eq!(a.repository, None, "a folder without git has no repository");
        assert_eq!(
            known(&config(&root), &state, BTreeSet::new()),
            vec![ox.clone()],
            "a missing legacy folder is not offered as a checkout"
        );
        assert!(raw(&state).is_array(), "reading never rewrites");

        let (changed, after) = edit(
            &state,
            ProjectEdit::Pin {
                project: a.id.clone(),
                pinned: true,
            },
        )
        .unwrap();
        assert_eq!(changed.as_deref(), Some(a.id.as_str()));
        assert_eq!(after[0].id, a.id);
        assert_eq!(after[1].id, b.id);
        let saved = raw(&state);
        assert_eq!(saved["version"], 2);
        assert_eq!(saved["projects"][0]["id"], a.id.as_str());
        assert_eq!(read(&state).unwrap(), after);
    }

    #[test]
    fn fields_from_a_newer_ox_survive_an_edit() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!({
                "version": 2,
                "layout": {"order": ["p1"]},
                "projects": [{
                    "id": "p1",
                    "name": "OX",
                    "folders": [ox],
                    "colour": "teal",
                    "workers": {"max": 3, "hosts": ["a"]}
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let (_, projects) = edit(
            &state,
            update(
                "p1",
                Change {
                    name: Some("OX core".into()),
                    ..Change::default()
                },
            ),
        )
        .unwrap();
        assert_eq!(projects[0].name, "OX core");
        let saved = raw(&state);
        assert_eq!(saved["layout"], json!({"order": ["p1"]}));
        assert_eq!(saved["projects"][0]["colour"], "teal");
        assert_eq!(
            saved["projects"][0]["workers"],
            json!({"max": 3, "hosts": ["a"]})
        );
        assert_eq!(saved["projects"][0]["name"], "OX core");
    }

    #[test]
    fn a_corrupt_file_is_reported_and_kept() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        fs::write(state.join(FILE), b"{\"version\":2,\"projects\":[{").unwrap();
        let message = read(&state).unwrap_err().to_string();
        assert!(message.starts_with("OX cannot read "), "{message}");
        assert!(message.ends_with(REPAIR), "{message}");
        let message = edit(&state, create("OX", &[&ox])).unwrap_err().to_string();
        assert!(message.starts_with("OX cannot read "), "{message}");
        assert_eq!(
            fs::read(state.join(FILE)).unwrap(),
            b"{\"version\":2,\"projects\":[{"
        );
        let (directory, errors) = listing(&config(&root), &state, BTreeSet::new());
        assert!(directory.projects.is_empty());
        assert_eq!(errors.len(), 1);
        assert_eq!(directory.projects_error.as_ref(), errors.first());
        let (directory, errors) = {
            fs::write(state.join(FILE), b"{\"version\":2,\"projects\":[]}").unwrap();
            listing(&config(&root), &state, BTreeSet::new())
        };
        assert_eq!((directory.projects_error, errors.len()), (None, 0));
    }

    #[test]
    fn creating_checks_names_folders_and_repositories() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let docs = mkdir(&root, "ox/docs");
        let file = root.join("file");
        fs::write(&file, b"").unwrap();
        let fail = |e: ProjectEdit| edit(&state, e).unwrap_err().to_string();
        assert_eq!(fail(create(" ", &[&ox])), "Give the project a name.");
        assert_eq!(
            fail(create("OX", &[])),
            "Choose at least one folder for the project."
        );
        assert_eq!(
            fail(create("OX", &[&file])),
            format!("{} is not a folder on this host.", file.display())
        );
        assert_eq!(
            fail(create("OX", &[Path::new("ox")])),
            "ox is not an absolute path on this host."
        );
        assert_eq!(
            fail(ProjectEdit::Create {
                name: "OX".into(),
                repository: Some("not a repo".into()),
                folders: vec![ox.clone()],
            }),
            "OX cannot read not a repo as a repository. Use owner/repo or a Git URL."
        );
        assert!(!state.join(FILE).exists(), "a refused edit writes nothing");

        let (id, projects) = edit(
            &state,
            ProjectEdit::Create {
                name: " OX ".into(),
                repository: Some("https://github.com/OxStack/ox.git".into()),
                // The same folder twice, once through `..`, is one folder.
                folders: vec![ox.clone(), docs.join("..")],
            },
        )
        .unwrap();
        let ox_project = &projects[0];
        assert_eq!(id.as_deref(), Some(ox_project.id.as_str()));
        assert_eq!(ox_project.name, "OX");
        assert_eq!(ox_project.folders, std::slice::from_ref(&ox));
        assert_eq!(
            ox_project.repository.as_deref(),
            Some("github.com/oxstack/ox")
        );
        assert_eq!(
            ox_project.repository_id,
            ox_host_service::checkout::repository("oxstack/ox").map(|r| r.id)
        );
        assert_eq!(
            fail(create("Again", &[&ox])),
            format!(
                "{} already belongs to OX. A folder can be in one project only.",
                ox.display()
            )
        );
        let (_, projects) = edit(&state, create("Docs", &[&docs])).unwrap();
        assert_eq!(projects.len(), 2, "a nested folder can be its own project");
    }

    #[test]
    fn create_without_a_repository_reads_the_origin_remote() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&ox)
                    .args(args)
                    .env_remove("GIT_DIR")
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:OxStack/OX.git"]);
        let (_, projects) = edit(&state, create("OX", &[&ox])).unwrap();
        assert_eq!(
            projects[0].repository.as_deref(),
            Some("github.com/oxstack/ox")
        );
        assert_eq!(
            projects[0].repository_id,
            ox_host_service::checkout::repository_id(&ox)
        );
    }

    #[test]
    fn each_edit_changes_only_what_it_names() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let web = mkdir(&root, "ox-web");
        let (id, _) = edit(&state, create("OX", &[&ox])).unwrap();
        let id = id.unwrap();
        let only = |projects: Vec<Project>| projects.into_iter().next().unwrap();

        let p = only(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        name: Some("OX app".into()),
                        repository: Some(Some("oxstack/ox".into())),
                        folders: Some(vec![ox.clone(), web.clone()]),
                        workers: Some(serde_json::from_value(json!({"future": 1})).unwrap()),
                        ..Change::default()
                    },
                ),
            )
            .unwrap()
            .1,
        );
        assert_eq!(p.name, "OX app");
        assert_eq!(p.repository.as_deref(), Some("github.com/oxstack/ox"));
        assert_eq!(p.folders, [ox.clone(), web.clone()]);
        assert_eq!(p.workers.unwrap().extra["future"], 1);

        let p = only(edit(&state, update(&id, Change::default())).unwrap().1);
        assert_eq!(p.name, "OX app", "an empty update changes nothing");
        assert!(p.repository.is_some());

        let p = only(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        repository: Some(None),
                        ..Change::default()
                    },
                ),
            )
            .unwrap()
            .1,
        );
        assert_eq!((p.repository, p.repository_id), (None, None));

        let p = only(
            edit(
                &state,
                ProjectEdit::Pin {
                    project: id.clone(),
                    pinned: true,
                },
            )
            .unwrap()
            .1,
        );
        let pinned = p.pinned_at.unwrap();
        let p = only(
            edit(
                &state,
                ProjectEdit::Pin {
                    project: id.clone(),
                    pinned: true,
                },
            )
            .unwrap()
            .1,
        );
        assert_eq!(p.pinned_at, Some(pinned), "pinning again keeps the order");
        let p = only(
            edit(
                &state,
                ProjectEdit::Pin {
                    project: id.clone(),
                    pinned: false,
                },
            )
            .unwrap()
            .1,
        );
        assert_eq!(p.pinned_at, None);

        // A folder deleted from disk can stay in the project; a new one must exist.
        fs::remove_dir(&web).unwrap();
        let p = only(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        folders: Some(vec![web.clone(), ox.clone()]),
                        ..Change::default()
                    },
                ),
            )
            .unwrap()
            .1,
        );
        assert_eq!(p.folders, [web.clone(), ox.clone()]);
        assert_eq!(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        folders: Some(vec![]),
                        ..Change::default()
                    }
                ),
            )
            .unwrap_err()
            .to_string(),
            "OX app needs at least one folder. Delete the project to remove it."
        );

        let (changed, projects) = edit(
            &state,
            ProjectEdit::Delete {
                project: id.clone(),
            },
        )
        .unwrap();
        assert_eq!((changed, projects.len()), (None, 0));
        assert!(ox.is_dir(), "deleting a project leaves its folders");
        assert_eq!(
            edit(&state, ProjectEdit::Delete { project: id })
                .unwrap_err()
                .to_string(),
            "That project no longer exists on this host."
        );
    }

    #[test]
    fn the_cli_keeps_add_and_remove_and_addresses_projects_by_name() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let web = mkdir(&root, "web");
        let run = |args: &[&str]| {
            cli(
                &state,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            )
        };
        let s = |p: &Path| p.to_str().unwrap().to_owned();
        run(&["add", &s(&ox)]).unwrap();
        run(&["add", &s(&ox)]).unwrap();
        assert_eq!(read(&state).unwrap().len(), 1, "adding again is a no-op");
        run(&["add-folder", "ox", &s(&web)]).unwrap();
        run(&["rename", "ox", "OX"]).unwrap();
        run(&["set-repo", "OX", "oxstack/ox"]).unwrap();
        run(&["pin", "OX"]).unwrap();
        let p = read(&state).unwrap().remove(0);
        assert_eq!(p.name, "OX");
        assert_eq!(p.folders, [ox.clone(), web.clone()]);
        assert!(p.pinned_at.is_some());
        assert_eq!(p.repository.as_deref(), Some("github.com/oxstack/ox"));
        run(&["set-repo", &p.id, "--clear"]).unwrap();
        assert_eq!(read(&state).unwrap()[0].repository, None);
        assert_eq!(
            summary(&read(&state).unwrap()),
            format!(
                "OX  {}  pinned\n  {}\n  {}\n",
                p.id,
                ox.display(),
                web.display()
            )
        );
        run(&["remove", &s(&ox)]).unwrap();
        assert_eq!(read(&state).unwrap()[0].folders, std::slice::from_ref(&web));
        run(&["remove", &s(&web)]).unwrap();
        assert!(
            read(&state).unwrap().is_empty(),
            "the last folder deletes it"
        );
        run(&["remove", &s(&web)]).unwrap();

        run(&["create", "Both", "--repo", "oxstack/ox", &s(&ox), &s(&web)]).unwrap();
        assert_eq!(read(&state).unwrap()[0].folders, [ox.clone(), web.clone()]);
        assert!(run(&["remove-folder", "Both", &s(&ox), &s(&web)]).is_err());
        assert!(run(&["create", "Empty"]).is_err());
        assert_eq!(
            run(&["delete", "nothing"]).unwrap_err().to_string(),
            "No project is called nothing."
        );
        run(&["unpin", "both"]).unwrap();
        run(&["delete", "Both"]).unwrap();
        assert!(read(&state).unwrap().is_empty());
        assert!(run(&["bogus"]).is_err());
    }

    #[test]
    fn a_project_records_where_new_sessions_start() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let run = |args: &[&str]| {
            cli(
                &state,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            )
        };
        run(&["create", "OX", ox.to_str().unwrap()]).unwrap();
        let id = read(&state).unwrap()[0].id.clone();
        run(&["new-session", "OX", "worktree"]).unwrap();
        assert_eq!(
            read(&state).unwrap()[0].new_session,
            Some(SessionStart::Worktree)
        );
        assert!(summary(&read(&state).unwrap()).contains("new sessions in a worktree"));
        assert!(run(&["new-session", "OX", "somewhere"]).is_err());
        run(&["new-session", "OX", "checkout"]).unwrap();
        assert_eq!(read(&state).unwrap()[0].new_session, None);
        // The setting survives a save of unrelated fields.
        edit(
            &state,
            update(
                &id,
                Change {
                    new_session: Some(SessionStart::Worktree),
                    ..Change::default()
                },
            ),
        )
        .unwrap();
        edit(
            &state,
            update(
                &id,
                Change {
                    name: Some("OX app".into()),
                    ..Change::default()
                },
            ),
        )
        .unwrap();
        let saved = read(&state).unwrap().remove(0);
        assert_eq!(saved.name, "OX app");
        assert_eq!(saved.new_session, Some(SessionStart::Worktree));
    }

    #[test]
    fn worker_rules_are_checked_set_and_kept_from_the_cli() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let run = |args: &[&str]| {
            cli(
                &state,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            )
        };
        run(&["create", "OX", ox.to_str().unwrap()]).unwrap();
        run(&["workers", "OX"]).unwrap();
        for (key, value) in [
            ("placement.default", "label:big"),
            ("placement.os", "linux"),
            ("placement.heavy", "build"),
            ("results", "ref"),
            ("result_max_age_days", "7"),
            ("default_route", "opencode:fixture/fast"),
            ("default_max_minutes", "90"),
            (
                "allowed_routes",
                "codex,claude:fixture,opencode:fixture/fast",
            ),
            ("max_permission", "write"),
            ("max_per_parent", "3"),
            ("approvals", "operator"),
            ("parent_read_commands", "true"),
            ("yolo_grant", "true"),
        ] {
            run(&["workers", "OX", "set", key, value]).unwrap();
        }
        let w = read(&state).unwrap()[0].workers.clone().unwrap();
        assert_eq!(
            serde_json::to_value(&w).unwrap(),
            json!({
                "placement": {"default": "label:big", "os": "linux", "named": {"heavy": "build"}},
                "results": "ref",
                "result_max_age_days": 7,
                "default_route": {"runtime": "opencode", "billing": {"api": "fixture/fast"}},
                "default_max_minutes": 90,
                "allowed_routes": [
                    {"runtime": "codex", "billing": "subscription"},
                    {"runtime": "claude", "billing": {"api": "fixture"}},
                    {"runtime": "opencode", "billing": {"api": "fixture/fast"}}
                ],
                "max_permission": "write",
                "max_per_parent": 3,
                "approvals": "operator",
                "parent_read_commands": true,
                "yolo_grant": true
            })
        );
        assert_eq!(
            crate::project_workers::show(Some(&w)),
            "placement.default = label:big\nplacement.os = linux\nplacement.heavy = build\nresults = ref\nresult_max_age_days = 7\ndefault_route = opencode:fixture/fast\ndefault_max_minutes = 90\nallowed_routes = codex,claude:fixture,opencode:fixture/fast\nmax_permission = write\nmax_per_parent = 3\napprovals = operator\nparent_read_commands = true\nyolo_grant = true\n"
        );
        let fail = |args: &[&str]| run(args).unwrap_err().to_string();
        assert_eq!(
            fail(&["workers", "OX", "set", "default_max_minutes", "0"]),
            "The default worker time limit must be between 1 and 10080 minutes."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "default_max_minutes", "10081"]),
            "The default worker time limit must be between 1 and 10080 minutes."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "max_per_parent", "0"]),
            "Allow at least one worker per session, or remove the limit to allow any number."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "result_max_age_days", "0"]),
            "Keep results for at least one day."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "allowed_routes", ","]),
            "Allow at least one route, or remove the route limit to allow every route."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "placement.default", " "]),
            "The placement default needs a host name or selector of 1 to 128 characters."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "placement.os", &"x".repeat(129)]),
            "The placement os needs a host name or selector of 1 to 128 characters."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "default_route", "opencode"]),
            "OpenCode runs on OX API models. Use opencode:ALIAS."
        );
        assert_eq!(
            fail(&["workers", "OX", "set", "max_permission", "root"]),
            "max_permission must be one of read, write, classifier, yolo."
        );
        assert!(
            fail(&["workers", "OX", "set", "bogus", "1"])
                .starts_with("bogus is not a worker setting.")
        );
        assert_eq!(
            read(&state).unwrap()[0].workers.as_ref(),
            Some(&w),
            "a refused setting changes nothing"
        );
        // The edit path itself refuses what a client could send.
        let mut bad = w.clone();
        bad.placement
            .as_mut()
            .unwrap()
            .named
            .insert("os".into(), "x".into());
        let id = read(&state).unwrap()[0].id.clone();
        assert_eq!(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        workers: Some(bad),
                        ..Change::default()
                    }
                )
            )
            .unwrap_err()
            .to_string(),
            "os is not a placement rule name. Set it as the placement os instead."
        );
        let mut bad = w.clone();
        bad.allowed_routes = Some(vec![]);
        assert!(
            edit(
                &state,
                update(
                    &id,
                    Change {
                        workers: Some(bad),
                        ..Change::default()
                    }
                )
            )
            .is_err()
        );

        for key in [
            "placement.heavy",
            "placement.default",
            "placement.os",
            "results",
            "result_max_age_days",
            "default_route",
            "default_max_minutes",
            "allowed_routes",
            "max_permission",
            "max_per_parent",
            "approvals",
            "parent_read_commands",
            "yolo_grant",
        ] {
            run(&["workers", "OX", "unset", key]).unwrap();
        }
        assert_eq!(
            read(&state).unwrap()[0].workers,
            None,
            "no rules is stored as none"
        );
        assert!(
            !raw(&state)["projects"][0]
                .as_object()
                .unwrap()
                .contains_key("workers")
        );
        assert!(run(&["workers", "OX", "frobnicate"]).is_err());
    }

    #[test]
    fn a_cli_change_reads_the_projects_inside_the_lock_and_keeps_a_concurrent_edit() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let run = |args: &[&str]| {
            cli(
                &state,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            )
        };
        run(&["create", "OX", ox.to_str().unwrap()]).unwrap();
        run(&["workers", "OX", "set", "yolo_grant", "true"]).unwrap();
        let (started, wait) = std::sync::mpsc::channel();
        let held = {
            let state = state.clone();
            std::thread::spawn(move || {
                // Another writer turns the grant off while holding the lock.
                edit_from(&state, None, |projects| {
                    started.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let p = &projects[0];
                    let mut workers = p.workers.clone().unwrap();
                    workers.yolo_grant = None;
                    Ok(Some(update(
                        p.id.clone(),
                        Change {
                            workers: Some(workers),
                            ..Change::default()
                        },
                    )))
                })
                .unwrap()
            })
        };
        wait.recv().unwrap();
        run(&["workers", "OX", "set", "approvals", "operator"]).unwrap();
        let first = held.join().unwrap();
        let w = read(&state).unwrap()[0].workers.clone().unwrap();
        assert_eq!(w.yolo_grant, None, "the grant turned off stays off");
        assert_eq!(
            w.approvals,
            Some(ox_desk_core::desktop_behavior::WorkerApprovals::Operator)
        );
        assert_eq!(load(&state).unwrap().revision, first.revision + 1);
    }

    #[test]
    fn sending_the_shown_repository_back_keeps_its_identity() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        // A saved identity its display cannot express, such as one an older OX wrote.
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!({"version": 2, "projects": [{
                "id": "p1", "name": "OX", "folders": [ox],
                "repository": "git.example.test:8443/Team/Tool", "repository_id": "saved-id"
            }]}))
            .unwrap(),
        )
        .unwrap();
        let set = |repo: &str| {
            edit(
                &state,
                update(
                    "p1",
                    Change {
                        repository: Some(Some(repo.into())),
                        ..Change::default()
                    },
                ),
            )
            .unwrap()
            .1
            .remove(0)
        };
        let p = set(" git.example.test:8443/Team/Tool ");
        assert_eq!(p.repository_id.as_deref(), Some("saved-id"));
        assert_eq!(
            p.repository.as_deref(),
            Some("git.example.test:8443/Team/Tool")
        );
        cli(
            &state,
            &["set-repo", "OX", "git.example.test:8443/Team/Tool"].map(String::from),
        )
        .unwrap();
        assert_eq!(
            read(&state).unwrap()[0].repository_id.as_deref(),
            Some("saved-id")
        );
        // A different value is read and saved.
        let p = set("https://git.example.test:8443/Team/Tool");
        let expected =
            ox_host_service::checkout::repository("https://git.example.test:8443/Team/Tool")
                .unwrap();
        assert_eq!(p.repository_id, Some(expected.id.clone()));
        assert_eq!(p.repository, Some(expected.display.clone()));
        // And its new display, sent back, keeps that identity.
        let p = set(&expected.display);
        assert_eq!(p.repository_id, Some(expected.id));
    }

    #[test]
    fn list_add_and_remove_print_the_registered_folders_as_before() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let zed = mkdir(&root, "zed");
        let ox = mkdir(&root, "ox");
        let web = mkdir(&root, "web");
        let gone = root.join("gone");
        // A legacy list, including a folder that no longer exists.
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!([zed, gone])).unwrap(),
        )
        .unwrap();
        assert_eq!(
            registered(&read(&state).unwrap()),
            format!("{}\n{}\n", gone.display(), zed.display())
        );
        edit(&state, create("Both", &[&web, &ox])).unwrap();
        let expected = format!(
            "{}\n{}\n{}\n{}\n",
            gone.display(),
            ox.display(),
            web.display(),
            zed.display()
        );
        assert_eq!(
            registered(&read(&state).unwrap()),
            expected,
            "sorted, every folder"
        );
        assert_eq!(registered(&[]), "");
        // Only the folder list: no names, ids or repositories.
        assert!(!expected.contains("Both"));
    }

    #[test]
    fn an_edit_against_an_old_revision_changes_nothing() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let saved = edit_at(&state, create("OX", &[&ox]), Some(0), &|_| Ok(true)).unwrap();
        assert_eq!(saved.revision, 1);
        let id = saved.changed.unwrap();
        let pin = |revision| {
            edit_at(
                &state,
                ProjectEdit::Pin {
                    project: id.clone(),
                    pinned: true,
                },
                revision,
                &|_| Ok(true),
            )
        };
        assert_eq!(pin(Some(0)).unwrap_err().to_string(), STALE);
        assert_eq!(pin(Some(7)).unwrap_err().to_string(), STALE);
        assert_eq!(load(&state).unwrap().revision, 1);
        assert!(read(&state).unwrap()[0].pinned_at.is_none());
        assert_eq!(pin(Some(1)).unwrap().revision, 2);
        assert_eq!(
            pin(None).unwrap().revision,
            3,
            "no revision applies as before"
        );
        assert_eq!(raw(&state)["revision"], 3);
    }

    #[test]
    fn a_legacy_folder_with_a_control_character_gets_a_usable_name() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let odd = mkdir(&root, "a\nb");
        fs::write(state.join(FILE), serde_json::to_vec(&json!([odd])).unwrap()).unwrap();
        let p = read(&state).unwrap().remove(0);
        assert_eq!(p.name, "a b");
        edit(
            &state,
            ProjectEdit::Pin {
                project: p.id,
                pinned: true,
            },
        )
        .unwrap();
        assert_eq!(read(&state).unwrap()[0].name, "a b");
    }

    #[test]
    fn typed_worker_rules_keep_fields_a_newer_ox_wrote() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!({"version": 2, "projects": [{
                "id": "p1", "name": "OX", "folders": [ox],
                "workers": {"max_per_parent": 2, "future": {"x": 1}},
                "yolo_grant_folders": ["/not/stored"]
            }]}))
            .unwrap(),
        )
        .unwrap();
        let p = read(&state).unwrap().remove(0);
        assert!(p.yolo_grant_folders.is_empty(), "reported, never read back");
        cli(
            &state,
            &["workers", "OX", "set", "approvals", "parent"].map(String::from),
        )
        .unwrap();
        let saved = raw(&state);
        assert_eq!(
            saved["projects"][0]["workers"],
            json!({"max_per_parent": 2, "approvals": "parent", "future": {"x": 1}})
        );
        assert!(saved["projects"][0].get("yolo_grant_folders").is_none());
    }

    #[test]
    fn yolo_grant_folders_are_the_listed_entries_inside_a_project() {
        let (_root, root) = dir();
        let ox = mkdir(&root, "ox");
        let sub = mkdir(&root, "ox/sub");
        let other = mkdir(&root, "other");
        let mut projects = vec![
            rules::find(&[legacy(ox.clone(), false)], "ox")
                .unwrap()
                .clone(),
        ];
        annotate_with(&[sub.clone(), other, ox.clone()], &mut projects);
        assert_eq!(projects[0].yolo_grant_folders, [sub, ox]);
        // Clearing grants removes previously reported folders without touching disk.
        annotate_with(&[], &mut projects);
        assert!(projects[0].yolo_grant_folders.is_empty());
    }

    #[test]
    fn the_new_thread_route_is_stored_with_the_projects_and_checked() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let ox = mkdir(&root, "ox");
        let only_claude = |r: Runtime| Ok(r == Runtime::Claude);
        let set = |route: Option<Route>, revision| {
            edit_at(
                &state,
                ProjectEdit::NewThreadRoute { route },
                revision,
                &only_claude,
            )
        };
        assert_eq!(
            load(&state).unwrap().new_thread_route,
            None,
            "none by default"
        );
        let claude = Runtime::Claude.route(Some("fixture/demo".into()));
        let saved = set(Some(claude.clone()), Some(0)).unwrap();
        assert_eq!(
            (
                saved.changed,
                saved.revision,
                saved.new_thread_route.clone()
            ),
            (None, 1, Some(claude.clone()))
        );
        assert_eq!(
            raw(&state)["new_thread_route"],
            json!({"runtime": "claude", "billing": {"api": "fixture/demo"}})
        );
        // A project edit keeps it, and reports it.
        let saved = edit_at(&state, create("OX", &[&ox]), Some(1), &only_claude).unwrap();
        assert_eq!(saved.new_thread_route, Some(claude.clone()));
        assert_eq!(saved.revision, 2);
        // Stale, uninstalled and malformed routes change nothing.
        assert_eq!(
            set(None, Some(1)).unwrap_err().to_string(),
            STALE,
            "an edit against an old revision"
        );
        assert_eq!(
            set(Some(Route::CODEX_SUBSCRIPTION), None)
                .unwrap_err()
                .to_string(),
            "Codex is not installed on this host, so a new thread cannot start on it."
        );
        assert!(
            set(Some(Runtime::Antigravity.route(Some("x".into()))), None)
                .unwrap_err()
                .to_string()
                .starts_with("Antigravity uses its own Google account")
        );
        let snapshot = load(&state).unwrap();
        assert_eq!(
            (snapshot.revision, snapshot.new_thread_route),
            (2, Some(claude.clone()))
        );
        // Kept when the runtime is gone later: the host reports what it stored.
        let (directory, errors) = listing(&config(&root), &state, BTreeSet::new());
        assert!(errors.is_empty());
        assert_eq!(directory.new_thread_route, Some(claude));
        assert!(directory.routes.is_empty(), "and offers no route for it");
        let saved = set(None, Some(2)).unwrap();
        assert_eq!((saved.new_thread_route, saved.revision), (None, 3));
        assert!(
            raw(&state).get("new_thread_route").is_none(),
            "unset is absent"
        );
        assert_eq!(read(&state).unwrap().len(), 1, "the projects are untouched");
    }

    #[test]
    fn a_saved_new_thread_route_of_an_impossible_shape_makes_the_file_unusable() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        fs::write(
            state.join(FILE),
            serde_json::to_vec(&json!({"version": 2, "projects": [],
                "new_thread_route": {"runtime": "opencode", "billing": "subscription"}}))
            .unwrap(),
        )
        .unwrap();
        let message = load(&state).unwrap_err().to_string();
        assert!(
            message.contains("the default route for new threads: OpenCode runs on OX API models"),
            "{message}"
        );
        assert!(message.ends_with(REPAIR), "{message}");
    }

    #[test]
    fn opencode_is_saved_as_the_new_thread_route_only_with_an_api_model_and_when_installed() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let everything = |_: Runtime| Ok(true);
        let nothing = |_: Runtime| Ok(false);
        let set = ["new-thread-route", "set", "opencode:sonnet"].map(String::from);
        let message = cli_with(&state, &set, &nothing).unwrap_err().to_string();
        assert!(
            message.starts_with("OpenCode is not installed on this host"),
            "{message}"
        );
        let message = edit_at(
            &state,
            ProjectEdit::NewThreadRoute {
                route: Some(Runtime::OpenCode.route(None)),
            },
            None,
            &everything,
        )
        .unwrap_err()
        .to_string();
        assert!(
            message.starts_with("OpenCode runs on OX API models"),
            "{message}"
        );
        assert!(!state.join(FILE).exists(), "nothing was saved");
        cli_with(&state, &set, &everything).unwrap();
        assert_eq!(
            load(&state).unwrap().new_thread_route,
            Some(Runtime::OpenCode.route(Some("sonnet".into())))
        );
        assert!(USAGE.contains("opencode:ALIAS"));
    }

    #[test]
    fn the_cli_shows_sets_and_unsets_the_new_thread_route() {
        let (_root, root) = dir();
        let state = mkdir(&root, "state");
        let run = |args: &[&str]| {
            cli_with(
                &state,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                &|r| Ok(matches!(r, Runtime::Codex | Runtime::Antigravity)),
            )
        };
        run(&["new-thread-route"]).unwrap();
        run(&["new-thread-route", "show"]).unwrap();
        run(&["new-thread-route", "set", "codex:fixture/demo"]).unwrap();
        assert_eq!(
            load(&state).unwrap().new_thread_route,
            Some(Route::codex_api("fixture/demo".into()))
        );
        run(&["new-thread-route", "set", "agy"]).unwrap();
        assert_eq!(
            load(&state).unwrap().new_thread_route,
            Some(Runtime::Antigravity.route(None))
        );
        let fail = |args: &[&str]| run(args).unwrap_err().to_string();
        assert_eq!(
            fail(&["new-thread-route", "set", "claude"]),
            "Claude Code is not installed on this host, so a new thread cannot start on it."
        );
        assert!(fail(&["new-thread-route", "set", "gpt"]).contains("is not a route"));
        assert_eq!(fail(&["new-thread-route", "frob"]), USAGE);
        assert_eq!(
            load(&state).unwrap().new_thread_route,
            Some(Runtime::Antigravity.route(None)),
            "a refused route changes nothing"
        );
        run(&["new-thread-route", "unset"]).unwrap();
        assert_eq!(load(&state).unwrap().new_thread_route, None);
        assert_eq!(load(&state).unwrap().revision, 3);
        assert_eq!(
            thread_route_line(Some(&Route::codex_api("fixture/demo".into()))),
            "codex:fixture/demo  OX API · fixture/demo\n"
        );
        assert_eq!(
            thread_route_line(None),
            "Not set. A new thread uses the route last used on that device, or asks.\n"
        );
    }

    fn config(root: &Path) -> crate::runtime::RuntimeConfig {
        crate::runtime::RuntimeConfig {
            ox: "/usr/bin/false".into(),
            path: "/nonexistent".into(),
            desktop: root.join("desktop"),
            home: None,
            codex_home: None,
            stock_clients: None,
        }
    }
}
