//! Desktop-owned recent projects. Only the OX helper knows where the legacy layout lives.
use ox_desk_core::host_protocol::{Scope, SessionResult};
use ox_desk_core::runtime::Billing;
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct ProjectRoute {
    pub project: PathBuf,
    pub api_model: Option<String>,
    #[serde(default)]
    pub runtime: ox_desk_core::runtime::Runtime,
}
use ox_desk_core::store::Route;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct LastWorkspace {
    pub project: PathBuf,
    pub recent: Vec<ProjectRoute>,
}
fn path() -> Option<PathBuf> {
    ox_desk_core::desktop_behavior::directory().map(|p| p.join("workspace.json"))
}

/// Whether removing a worktree that holds uncommitted or ignored files asks first.
/// On by default; the setting that turns it off is in Settings, under Workspace.
pub const CONFIRM_WORKTREE_REMOVAL: &str = "confirm-worktree-removal.json";

pub fn confirm_worktree_removal() -> bool {
    read_preference::<bool>(CONFIRM_WORKTREE_REMOVAL).unwrap_or(true)
}

pub fn set_confirm_worktree_removal(confirm: bool) -> io::Result<()> {
    let Some(dir) = ox_desk_core::desktop_behavior::directory() else {
        return Err(io::Error::other("Desktop state directory unavailable"));
    };
    write_json(&dir.join(CONFIRM_WORKTREE_REMOVAL), &confirm)
}

pub fn read_preference<T: serde::de::DeserializeOwned>(name: &str) -> io::Result<T> {
    let path = path()
        .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))?
        .with_file_name(name);
    serde_json::from_reader(io::BufReader::new(fs::File::open(path)?)).map_err(io::Error::from)
}
pub(crate) use ox_desk_core::state_file::{update_preference_at, write_json};

enum WriteTask {
    Layout(String, crate::views::host::layout::Layout),
    Save(Option<String>, PathBuf, Route),
    Host(Option<String>),
    Checkout(String, Checkout),
    Sidebar(String, crate::sidebar_state::SidebarState),
    SeenResult(String, Scope, String, SessionResult),
    Stash(PathBuf, ox_desk_core::mentions::PromptStash),
    Drafts(
        PathBuf,
        Option<ox_desk_core::conversation_drafts::DraftFile>,
        Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    ),
    ConfirmWorktreeRemoval(bool, flume::Sender<io::Result<()>>),
    Notifications(
        crate::app::notifications::Settings,
        flume::Sender<io::Result<()>>,
    ),
    Flush(flume::Sender<()>),
}
fn coalesce_segment(tasks: Vec<WriteTask>) -> Vec<WriteTask> {
    if tasks.len() <= 1 {
        return tasks;
    }
    let mut keep = vec![true; tasks.len()];
    let mut last_layout: std::collections::HashMap<(String, Option<PathBuf>), usize> =
        std::collections::HashMap::new();
    let mut last_sidebar: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut last_drafts: std::collections::HashMap<PathBuf, usize> =
        std::collections::HashMap::new();
    let mut last_stash = std::collections::HashMap::new();
    let mut last_host: Option<usize> = None;

    for (idx, task) in tasks.iter().enumerate() {
        match task {
            WriteTask::Layout(name, layout) => {
                let key = (name.clone(), layout.active_project().map(Path::to_path_buf));
                if let Some(prev) = last_layout.insert(key, idx) {
                    keep[prev] = false;
                }
            }
            WriteTask::Sidebar(name, _) => {
                if let Some(prev) = last_sidebar.insert(name.clone(), idx) {
                    keep[prev] = false;
                }
            }
            WriteTask::Drafts(path, _, _) => {
                if let Some(prev) = last_drafts.insert(path.clone(), idx) {
                    keep[prev] = false;
                }
            }
            WriteTask::Host(_) => {
                if let Some(prev) = last_host.replace(idx) {
                    keep[prev] = false;
                }
            }
            WriteTask::Stash(path, _) => {
                if let Some(prev) = last_stash.insert(path, idx) {
                    keep[prev] = false;
                }
            }
            WriteTask::Checkout(..)
            | WriteTask::SeenResult(..)
            | WriteTask::Save(..)
            | WriteTask::ConfirmWorktreeRemoval(..)
            | WriteTask::Notifications(..)
            | WriteTask::Flush(_) => {}
        }
    }

    tasks
        .into_iter()
        .zip(keep)
        .filter_map(|(task, kept)| kept.then_some(task))
        .collect()
}

fn coalesce_write_tasks(tasks: Vec<WriteTask>) -> Vec<WriteTask> {
    if tasks.len() <= 1 {
        return tasks;
    }
    let mut out = Vec::with_capacity(tasks.len());
    let mut segment = Vec::new();
    for task in tasks {
        if matches!(task, WriteTask::Flush(_)) {
            out.extend(coalesce_segment(std::mem::take(&mut segment)));
            out.push(task);
        } else {
            segment.push(task);
        }
    }
    out.extend(coalesce_segment(segment));
    out
}

fn writer() -> &'static std::sync::mpsc::Sender<WriteTask> {
    static WRITER: OnceLock<std::sync::mpsc::Sender<WriteTask>> = OnceLock::new();
    WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut batch = vec![first];
                batch.extend(rx.try_iter());
                for task in coalesce_write_tasks(batch) {
                    match task {
                        WriteTask::Layout(name, layout) => {
                            if let Some(path) = path()
                                && let Err(e) = crate::views::host::layout::SavedLayouts::save_at(
                                    &path.with_file_name(name),
                                    layout,
                                )
                            {
                                eprintln!("Could not save desktop layout: {e}")
                            }
                        }
                        WriteTask::Checkout(repo, checkout) => {
                            if let Some(path) = path()
                                && let Err(e) = update_preference_at(
                                    &path.with_file_name("project-hosts.json"),
                                    ProjectHosts::new,
                                    |mut hosts| {
                                        hosts.insert(repo, checkout);
                                        hosts
                                    },
                                )
                            {
                                eprintln!("Could not remember project host: {e}");
                            }
                        }
                        WriteTask::Host(id) => {
                            if let Some(path) = path()
                                && let Err(e) =
                                    write_json(&path.with_file_name("selected-host.json"), &id)
                            {
                                eprintln!("Could not remember selected host: {e}");
                            }
                        }
                        WriteTask::Sidebar(name, state) => {
                            if let Some(path) = path()
                                && let Err(e) = crate::sidebar_state::SidebarState::save_at(
                                    &path.with_file_name(name),
                                    state,
                                )
                            {
                                eprintln!("Could not save sidebar metadata: {e}")
                            }
                        }
                        WriteTask::SeenResult(name, scope, thread, result) => {
                            if let Some(path) = path()
                                && let Err(e) = update_preference_at(
                                    &path.with_file_name(name),
                                    SeenResults::default,
                                    |mut results| {
                                        results.record(&scope, &thread, &result);
                                        results
                                    },
                                )
                            {
                                eprintln!("Could not remember viewed session result: {e}");
                            }
                        }
                        WriteTask::Stash(path, stash) => {
                            if let Err(error) = stash.save(&path) {
                                eprintln!("Could not save prompt stash: {error}");
                            }
                        }
                        WriteTask::Drafts(path, drafts, on_removed) => {
                            let result = match drafts {
                                Some(saved) => saved.save(&path),
                                None => {
                                    ox_desk_core::conversation_drafts::remove(&path).inspect(|()| {
                                        if let Some((empty_at, generation)) = on_removed {
                                            empty_at.store(
                                                generation,
                                                std::sync::atomic::Ordering::Release,
                                            );
                                        }
                                    })
                                }
                            };
                            if let Err(error) = result {
                                eprintln!("ox-desktop: could not save composer drafts: {error}");
                            }
                        }
                        WriteTask::ConfirmWorktreeRemoval(confirm, reply) => {
                            let _ = reply.try_send(set_confirm_worktree_removal(confirm));
                        }
                        WriteTask::Notifications(settings, reply) => {
                            let _ = reply.try_send(settings.write_to_disk());
                        }
                        WriteTask::Flush(done) => {
                            let _ = done.try_send(());
                        }
                        WriteTask::Save(name, project, route) => {
                            if let Some(path) = path()
                                && let Err(err) = LastWorkspace::save_at(
                                    &name
                                        .as_ref()
                                        .map_or(path.clone(), |name| path.with_file_name(name)),
                                    &project,
                                    &route,
                                    || {
                                        if name.is_some() {
                                            LastWorkspace::default()
                                        } else {
                                            LastWorkspace::previous()
                                        }
                                    },
                                )
                            {
                                eprintln!("Could not remember workspace selection: {err}");
                            }
                        }
                    }
                }
            }
        });
        tx
    })
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Checkout {
    pub host: Option<String>,
    pub path: PathBuf,
}
pub(crate) type ProjectHosts = std::collections::BTreeMap<String, Checkout>;
pub(crate) fn remember_checkout(repo: String, checkout: Checkout) {
    let _ = writer().send(WriteTask::Checkout(repo, checkout));
}
pub fn remember_host(id: Option<String>) {
    let _ = writer().send(WriteTask::Host(id));
}

pub fn remember_layout(name: String, layout: crate::views::host::layout::Layout) {
    let _ = writer().send(WriteTask::Layout(name, layout));
}
pub fn remember_sidebar(name: String, state: crate::sidebar_state::SidebarState) {
    let _ = writer().send(WriteTask::Sidebar(name, state));
}

/// The most recent result viewed in each thread on this host and desktop,
/// persisted as a JSON map ordered from least-recently-viewed to most-recently-viewed
/// so older releases read the exact same object shape while newer releases retain
/// viewing recency across reloads.
#[derive(Default)]
pub(crate) struct SeenResults {
    entries: std::collections::HashMap<String, SessionResult>,
    order: std::collections::VecDeque<String>,
}

impl Serialize for SeenResults {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.order
                .iter()
                .filter_map(|key| self.entries.get(key).map(|value| (key, value))),
        )
    }
}

impl<'de> Deserialize<'de> for SeenResults {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SeenVisitor;

        impl<'de> serde::de::Visitor<'de> for SeenVisitor {
            type Value = SeenResults;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map of seen session results")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let cap = map.size_hint().unwrap_or(0);
                let mut entries = std::collections::HashMap::with_capacity(cap);
                let mut order = std::collections::VecDeque::with_capacity(cap);
                while let Some((key, value)) = map.next_entry::<String, SessionResult>()? {
                    if entries.insert(key.clone(), value).is_some()
                        && let Some(pos) = order.iter().position(|existing| existing == &key)
                    {
                        order.remove(pos);
                    }
                    order.push_back(key);
                }
                Ok(SeenResults { entries, order })
            }
        }

        deserializer.deserialize_map(SeenVisitor)
    }
}

impl SeenResults {
    pub(crate) const FILE_NAME: &'static str = "seen-results.json";
    const MAX_ENTRIES: usize = 2000;

    fn key(scope: &Scope, thread: &str) -> String {
        // Route includes the full API alias, which can differ for identical native IDs.
        serde_json::to_string(&(scope, thread)).expect("session identity serializes")
    }

    pub(crate) fn contains(&self, scope: &Scope, thread: &str, result: &SessionResult) -> bool {
        self.entries
            .get(&Self::key(scope, thread))
            .is_some_and(|seen| seen.turn == result.turn || seen.completed_at > result.completed_at)
    }

    pub(crate) fn record(&mut self, scope: &Scope, thread: &str, result: &SessionResult) -> bool {
        if self.contains(scope, thread, result) {
            return false;
        }
        let key = Self::key(scope, thread);
        if self.entries.insert(key.clone(), result.clone()).is_some()
            && let Some(pos) = self.order.iter().position(|existing| existing == &key)
        {
            self.order.remove(pos);
        }
        self.order.push_back(key);
        self.cap_growth();
        true
    }

    fn cap_growth(&mut self) {
        while self.entries.len() > Self::MAX_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

pub(crate) fn remember_seen_result(
    name: String,
    scope: Scope,
    thread: String,
    result: SessionResult,
) {
    let _ = writer().send(WriteTask::SeenResult(name, scope, thread, result));
}
pub(crate) fn save_stash(path: PathBuf, stash: ox_desk_core::mentions::PromptStash) {
    let _ = writer().send(WriteTask::Stash(path, stash));
}
pub(crate) fn save_draft_file(
    path: PathBuf,
    drafts: Option<ox_desk_core::conversation_drafts::DraftFile>,
    on_removed: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
) {
    let _ = writer().send(WriteTask::Drafts(path, drafts, on_removed));
}
pub(crate) fn save_confirm_worktree_removal_async(
    confirm: bool,
) -> flume::Receiver<io::Result<()>> {
    let (tx, rx) = flume::bounded(1);
    if writer()
        .send(WriteTask::ConfirmWorktreeRemoval(confirm, tx))
        .is_err()
    {
        let (fallback_tx, fallback_rx) = flume::bounded(1);
        let _ = fallback_tx.try_send(Err(io::Error::other(
            "Desktop state writer thread is unavailable",
        )));
        return fallback_rx;
    }
    rx
}

pub(crate) fn save_notifications_async(
    settings: crate::app::notifications::Settings,
) -> flume::Receiver<io::Result<()>> {
    let (tx, rx) = flume::bounded(1);
    if writer()
        .send(WriteTask::Notifications(settings, tx))
        .is_err()
    {
        let (fallback_tx, fallback_rx) = flume::bounded(1);
        let _ = fallback_tx.try_send(Err(io::Error::other(
            "Desktop state writer thread is unavailable",
        )));
        return fallback_rx;
    }
    rx
}

pub(crate) fn flush_writes() {
    let (done, rx) = flume::bounded(1);
    if writer().send(WriteTask::Flush(done)).is_ok() {
        let _ = rx.recv();
    }
}
pub fn finish_writes(cx: &gpui::App) {
    cx.on_app_quit(|_| {
        let (done, rx) = flume::bounded(1);
        let _ = writer().send(WriteTask::Flush(done));
        async move {
            let _ = rx.recv_async().await;
        }
    })
    .detach();
}

impl LastWorkspace {
    fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_reader(io::BufReader::new(fs::File::open(path)?)).map_err(io::Error::from)
    }
    fn previous() -> Self {
        static PREVIOUS: OnceLock<LastWorkspace> = OnceLock::new();
        PREVIOUS
            .get_or_init(|| {
                crate::settings::previous_workspace()
                    .ok()
                    .flatten()
                    .filter(|r| r.project.is_absolute())
                    .map(|r| Self {
                        project: r.project.clone(),
                        recent: vec![ProjectRoute {
                            project: r.project,
                            api_model: r.api_model,
                            ..Default::default()
                        }],
                    })
                    .unwrap_or_default()
            })
            .clone()
    }
    pub fn load() -> Self {
        path()
            .and_then(|p| Self::read(&p).ok())
            .unwrap_or_else(Self::previous)
    }
    /// The route saved for this project, if the user has ever opened it.
    pub fn saved_route(&self, project: &Path) -> Option<Route> {
        self.recent
            .iter()
            .find(|r| r.project == project)
            .map(|r| r.runtime.route(r.api_model.clone()))
    }
    pub fn route(&self, project: &Path) -> Route {
        self.recent
            .iter()
            .find(|r| r.project == project)
            .map(|r| r.runtime.route(r.api_model.clone()))
            .unwrap_or(Route::CODEX_SUBSCRIPTION)
    }
    pub fn remember(&mut self, project: &Path, route: &Route) {
        self.project = project.into();
        self.recent.retain(|r| r.project != project);
        self.recent.insert(
            0,
            ProjectRoute {
                runtime: route.runtime,
                project: project.into(),
                api_model: match &route.billing {
                    Billing::Subscription => None,
                    Billing::Api(m) => Some(m.clone()),
                },
            },
        );
    }
    pub fn save(name: Option<String>, project: &Path, route: &Route) -> io::Result<()> {
        writer()
            .send(WriteTask::Save(name, project.into(), route.clone()))
            .map_err(|_| io::Error::other("Workspace writer closed"))
    }
    fn save_at(
        path: &Path,
        project: &Path,
        route: &Route,
        initial: impl FnOnce() -> Self,
    ) -> io::Result<()> {
        update_preference_at(path, initial, |mut state| {
            state.remember(project, route);
            state
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::SessionOutcome;

    #[test]
    fn viewed_results_survive_reload_and_stay_specific_to_the_turn_and_route() {
        let scope = Scope {
            project: "/work".into(),
            route: Route::codex_api("provider/one".into()),
        };
        let other = Scope {
            route: Route::codex_api("provider/two".into()),
            ..scope.clone()
        };
        let first = SessionResult {
            turn: "first".into(),
            completed_at: 100,
            outcome: SessionOutcome::Failed,
        };
        let next = SessionResult {
            turn: "next".into(),
            completed_at: 101,
            outcome: SessionOutcome::Completed,
        };
        let mut seen = SeenResults::default();
        assert!(seen.record(&scope, "session", &first));
        let mut reloaded: SeenResults =
            serde_json::from_value(serde_json::to_value(seen).unwrap()).unwrap();
        assert!(reloaded.contains(&scope, "session", &first));
        assert!(!reloaded.contains(&other, "session", &first));
        assert!(!reloaded.contains(&scope, "another", &first));
        assert!(!reloaded.contains(&scope, "session", &next));
        assert!(reloaded.record(&scope, "session", &next));
        assert!(!reloaded.record(&scope, "session", &first));
    }

    #[test]
    fn concurrent_saves_keep_each_project_and_the_migrated_route() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("workspace.json");
        std::thread::scope(|scope| {
            for i in 0..5 {
                let path = &path;
                scope.spawn(move || {
                    LastWorkspace::save_at(
                        path,
                        Path::new(&format!("/p{i}")),
                        &Route::codex_api(format!("models/{i}")),
                        || LastWorkspace {
                            project: "/prior".into(),
                            recent: vec![ProjectRoute {
                                runtime: Default::default(),
                                project: "/prior".into(),
                                api_model: Some("old/model".into()),
                            }],
                        },
                    )
                    .unwrap()
                });
            }
        });
        let state = LastWorkspace::read(&path).unwrap();
        assert_eq!(state.recent.len(), 6);
        assert_eq!(
            state.route(Path::new("/prior")),
            Route::codex_api("old/model".into())
        );
        assert_eq!(
            state.route(Path::new("/p3")),
            Route::codex_api("models/3".into())
        );
    }

    #[test]
    fn stash_writes_coalesce_only_for_the_same_path() {
        let tasks = ["a", "b", "a"]
            .into_iter()
            .map(|p| WriteTask::Stash(p.into(), Default::default()))
            .collect();
        let result = coalesce_write_tasks(tasks);
        assert!(
            matches!(&result[..],[WriteTask::Stash(b,_),WriteTask::Stash(a,_)] if b==Path::new("b") && a==Path::new("a"))
        );
    }
    #[test]
    fn coalesce_write_tasks_collapses_drag_bursts_and_respects_flush_barriers() {
        let mut tasks = Vec::new();
        for _ in 0..120 {
            tasks.push(WriteTask::Layout(
                "layout.json".into(),
                crate::views::host::layout::Layout::default(),
            ));
        }
        tasks.push(WriteTask::Host(Some("a".into())));
        tasks.push(WriteTask::Host(Some("b".into())));
        tasks.push(WriteTask::Sidebar(
            "sidebar.json".into(),
            crate::sidebar_state::SidebarState::default(),
        ));
        tasks.push(WriteTask::Sidebar(
            "sidebar.json".into(),
            crate::sidebar_state::SidebarState::default(),
        ));
        let (tx, _rx) = flume::bounded(1);
        tasks.push(WriteTask::Flush(tx));
        tasks.push(WriteTask::Host(Some("c".into())));

        let coalesced = coalesce_write_tasks(tasks);
        assert_eq!(coalesced.len(), 5);
        assert!(matches!(coalesced[0], WriteTask::Layout(..)));
        assert!(matches!(&coalesced[1], WriteTask::Host(Some(id)) if id == "b"));
        assert!(matches!(coalesced[2], WriteTask::Sidebar(..)));
        assert!(matches!(coalesced[3], WriteTask::Flush(_)));
        assert!(matches!(&coalesced[4], WriteTask::Host(Some(id)) if id == "c"));
    }

    #[test]
    fn seen_results_evicts_least_recently_viewed_and_retains_older_newly_viewed_entries() {
        let scope = Scope {
            project: "/work".into(),
            route: Route::codex_api("provider/one".into()),
        };
        let mut seen = SeenResults::default();
        for i in 0..(SeenResults::MAX_ENTRIES + 25) {
            let result = SessionResult {
                turn: format!("turn-{i}"),
                completed_at: 1000 + i as i64,
                outcome: SessionOutcome::Completed,
            };
            assert!(seen.record(&scope, &format!("thread-{i}"), &result));
        }
        assert_eq!(seen.entries.len(), SeenResults::MAX_ENTRIES);
        let evicted = SessionResult {
            turn: "turn-0".into(),
            completed_at: 1000,
            outcome: SessionOutcome::Completed,
        };
        let newest = SessionResult {
            turn: format!("turn-{}", SeenResults::MAX_ENTRIES + 24),
            completed_at: 1000 + (SeenResults::MAX_ENTRIES + 24) as i64,
            outcome: SessionOutcome::Completed,
        };
        assert!(!seen.contains(&scope, "thread-0", &evicted));
        assert!(seen.contains(
            &scope,
            &format!("thread-{}", SeenResults::MAX_ENTRIES + 24),
            &newest,
        ));

        // Viewing an older completed thread when full must keep it acknowledged
        // immediately and after a JSON round-trip.
        let older = SessionResult {
            turn: "ancient-turn".into(),
            completed_at: 5,
            outcome: SessionOutcome::Failed,
        };
        assert!(seen.record(&scope, "ancient-thread", &older));
        assert_eq!(seen.entries.len(), SeenResults::MAX_ENTRIES);
        assert!(seen.contains(&scope, "ancient-thread", &older));

        let raw = serde_json::to_string(&seen).unwrap();
        let reloaded: SeenResults = serde_json::from_str(&raw).unwrap();
        assert!(reloaded.contains(&scope, "ancient-thread", &older));
        assert!(reloaded.contains(
            &scope,
            &format!("thread-{}", SeenResults::MAX_ENTRIES + 24),
            &newest,
        ));
    }
}
