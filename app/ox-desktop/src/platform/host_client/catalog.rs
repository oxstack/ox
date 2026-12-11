use super::*;
use ox_desk_core::host_protocol::SessionView;
use std::{
    collections::HashMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Clone)]
pub(crate) enum CatalogEvent {
    NoHostStatus,
    Notice(crate::app::notifications::Notice),
    Host(ox_desk_core::host_protocol::HostInfo),
    Projects(Option<ox_desk_core::host_protocol::ProjectDirectory>),
    /// The host's defined projects, or None when it does not advertise `PROJECTS`.
    Defined(Option<crate::defined::Defined>),
    Reset,
    Disconnected(io::ErrorKind),
    Waiting(Scope, HashSet<String>),
    DraftWaiting(Scope, bool),
    Archived(Scope, std::collections::HashSet<String>),
    Replace(Scope, Vec<SessionView>),
    Update(Scope, SessionView),
}
impl CatalogEvent {
    fn is_resource_only(&self) -> bool {
        matches!(self, Self::NoHostStatus | Self::Host(_) | Self::Projects(_))
    }

    /// Adapt a shared catalog mutation, adding the desktop-only host decoration.
    fn from_live(
        event: ox_desk_core::live_catalog::LiveCatalogEvent,
        host_name: &Option<String>,
    ) -> Self {
        use ox_desk_core::live_catalog::LiveCatalogEvent as Live;
        match event {
            Live::Reset => Self::Reset,
            Live::Archived(scope, ids) => Self::Archived(scope, ids),
            Live::DraftWaiting(scope, waiting) => Self::DraftWaiting(scope, waiting),
            Live::Waiting(scope, ids) => Self::Waiting(scope, ids),
            Live::Replace(scope, rows) => Self::Replace(scope, rows),
            Live::Update(scope, row) => Self::Update(scope, row),
            Live::Notice(notice) => Self::Notice(crate::app::notifications::Notice {
                host_name: host_name.clone(),
                cursor: notice.cursor,
                scope: notice.scope,
                thread: notice.thread,
                title: notice.title,
                kind: notice.kind,
                goal_reached: notice.goal_reached,
                detail: notice.detail,
                approval: notice.approval,
            }),
        }
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum HubKey {
    Local(Option<PathBuf>),
    Remote {
        id: String,
        origin: String,
        pairing_id: String,
    },
}

impl HubKey {
    fn for_link(link: &HostLink) -> Self {
        match link.remote() {
            Some(host) => Self::Remote {
                id: host.id.clone(),
                origin: host.origin.clone(),
                pairing_id: host.pairing_id().to_owned(),
            },
            None => Self::Local(Paths::discover().ok().map(|paths| paths.socket)),
        }
    }
}

enum HubSignal {
    Upgrade,
    Stop,
}

#[derive(Default)]
struct ScopeSnapshot {
    sessions: Vec<SessionView>,
    session_index: HashMap<String, usize>,
    archived: Option<HashSet<String>>,
    waiting: Option<HashSet<String>>,
    draft_waiting: Option<bool>,
}

#[derive(Default)]
struct LiveSnapshot {
    connected: bool,
    last_disconnected: Option<io::ErrorKind>,
    no_host_status: bool,
    host: Option<ox_desk_core::host_protocol::HostInfo>,
    projects: Option<Option<ox_desk_core::host_protocol::ProjectDirectory>>,
    defined: Option<Option<crate::defined::Defined>>,
    reset_seen: bool,
    scopes: HashMap<Scope, ScopeSnapshot>,
}

impl LiveSnapshot {
    fn apply(&mut self, event: &CatalogEvent) {
        if let CatalogEvent::Disconnected(kind) = event {
            *self = Self {
                connected: false,
                last_disconnected: Some(*kind),
                ..Self::default()
            };
            return;
        }
        self.connected = true;
        self.last_disconnected = None;
        match event {
            CatalogEvent::Notice(_) => {}
            CatalogEvent::NoHostStatus => {
                self.no_host_status = true;
                self.host = None;
            }
            CatalogEvent::Host(info) => {
                self.no_host_status = false;
                self.host = Some(info.clone());
            }
            CatalogEvent::Projects(directory) => {
                self.projects = Some(directory.clone());
            }
            CatalogEvent::Defined(defined) => {
                self.defined = Some(defined.clone());
            }
            CatalogEvent::Reset => {
                self.reset_seen = true;
                self.scopes.clear();
            }
            CatalogEvent::Archived(scope, ids) => {
                self.scopes.entry(scope.clone()).or_default().archived = Some(ids.clone());
            }
            CatalogEvent::Waiting(scope, ids) => {
                self.scopes.entry(scope.clone()).or_default().waiting = Some(ids.clone());
            }
            CatalogEvent::DraftWaiting(scope, waiting) => {
                self.scopes.entry(scope.clone()).or_default().draft_waiting = Some(*waiting);
            }
            CatalogEvent::Replace(scope, rows) => {
                let entry = self.scopes.entry(scope.clone()).or_default();
                entry.sessions = rows.clone();
                entry.session_index = entry
                    .sessions
                    .iter()
                    .enumerate()
                    .map(|(index, row)| (row.id.clone(), index))
                    .collect();
            }
            CatalogEvent::Update(scope, row) => {
                let entry = self.scopes.entry(scope.clone()).or_default();
                if let Some(&index) = entry.session_index.get(&row.id) {
                    entry.sessions[index] = row.clone();
                } else {
                    let index = entry.sessions.len();
                    entry.session_index.insert(row.id.clone(), index);
                    entry.sessions.push(row.clone());
                }
            }
            CatalogEvent::Disconnected(_) => unreachable!(),
        }
    }

    fn replay(&self, resources: bool) -> Vec<CatalogEvent> {
        let mut out = Vec::new();
        if !self.connected {
            if let Some(kind) = self.last_disconnected {
                out.push(CatalogEvent::Disconnected(kind));
            }
            return out;
        }
        if resources {
            if self.no_host_status {
                out.push(CatalogEvent::NoHostStatus);
            } else if let Some(host) = &self.host {
                out.push(CatalogEvent::Host(host.clone()));
            }
            if let Some(projects) = &self.projects {
                out.push(CatalogEvent::Projects(projects.clone()));
            }
        }
        if let Some(defined) = &self.defined {
            out.push(CatalogEvent::Defined(defined.clone()));
        }
        if self.reset_seen {
            out.push(CatalogEvent::Reset);
        }
        for (scope, state) in &self.scopes {
            if !state.sessions.is_empty() {
                out.push(CatalogEvent::Replace(scope.clone(), state.sessions.clone()));
            }
            if let Some(ids) = &state.archived {
                out.push(CatalogEvent::Archived(scope.clone(), ids.clone()));
            }
            if let Some(ids) = &state.waiting {
                out.push(CatalogEvent::Waiting(scope.clone(), ids.clone()));
            }
            if let Some(waiting) = state.draft_waiting {
                out.push(CatalogEvent::DraftWaiting(scope.clone(), waiting));
            }
        }
        out
    }
}

struct Subscriber {
    id: u64,
    resources: bool,
    tx: flume::Sender<CatalogEvent>,
}

struct HubState {
    resources: bool,
    closed: bool,
    snapshot: LiveSnapshot,
    subscribers: Vec<Subscriber>,
}

impl HubState {
    fn new(resources: bool) -> Self {
        Self {
            resources,
            closed: false,
            snapshot: LiveSnapshot::default(),
            subscribers: Vec::new(),
        }
    }

    /// Register a subscriber, replay current live state, and report whether
    /// the shared stream must upgrade from `resources = false` to `true`.
    fn subscribe(&mut self, id: u64, resources: bool) -> (flume::Receiver<CatalogEvent>, bool) {
        let (tx, rx) = flume::unbounded();
        for event in self.snapshot.replay(resources) {
            let _ = tx.send(event);
        }
        self.subscribers.push(Subscriber { id, resources, tx });
        let upgrade = resources && !self.resources;
        if upgrade {
            self.resources = true;
        }
        (rx, upgrade)
    }

    fn broadcast(&mut self, event: CatalogEvent) -> bool {
        if self.closed {
            return false;
        }
        self.snapshot.apply(&event);
        let resource_only = event.is_resource_only();
        self.subscribers.retain(|sub| {
            if resource_only && !sub.resources {
                return !sub.tx.is_disconnected();
            }
            sub.tx.send(event.clone()).is_ok()
        });
        !self.subscribers.is_empty()
    }
}

struct SharedHub {
    state: Mutex<HubState>,
    // Drop disconnects even a reader asleep on an idle socket.
    socket: Mutex<Option<UnixStream>>,
    signal: Mutex<mpsc::Sender<HubSignal>>,
    upgrading: AtomicBool,
}

impl SharedHub {
    fn shutdown_socket(&self) {
        if let Some(stream) = self.socket.lock().unwrap().take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn notify(&self, signal: HubSignal) {
        let _ = self.signal.lock().unwrap().send(signal);
    }
}

fn hubs() -> &'static Mutex<HashMap<HubKey, Arc<SharedHub>>> {
    static HUBS: OnceLock<Mutex<HashMap<HubKey, Arc<SharedHub>>>> = OnceLock::new();
    HUBS.get_or_init(Mutex::default)
}

fn next_subscriber_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct CatalogWatch {
    key: HubKey,
    subscriber_id: u64,
    hub: Arc<SharedHub>,
}

impl Drop for CatalogWatch {
    fn drop(&mut self) {
        let stop = {
            let mut map = hubs().lock().unwrap();
            let mut state = self.hub.state.lock().unwrap();
            state.subscribers.retain(|sub| sub.id != self.subscriber_id);
            if state.subscribers.is_empty() {
                state.closed = true;
                if map
                    .get(&self.key)
                    .is_some_and(|entry| Arc::ptr_eq(entry, &self.hub))
                {
                    map.remove(&self.key);
                }
                true
            } else {
                false
            }
        };
        if stop {
            self.hub.notify(HubSignal::Stop);
            self.hub.shutdown_socket();
        }
    }
}

impl HostLink {
    pub(crate) fn watch_catalog(
        &self,
        resources: bool,
    ) -> io::Result<(CatalogWatch, flume::Receiver<CatalogEvent>)> {
        let key = HubKey::for_link(self);
        let subscriber_id = next_subscriber_id();
        let mut upgrade_hub = None;
        let (hub, rx) = {
            let mut map = hubs().lock().unwrap();
            if let Some(existing) = map.get(&key).cloned() {
                let mut state = existing.state.lock().unwrap();
                if !state.closed {
                    let (rx, upgrade) = state.subscribe(subscriber_id, resources);
                    drop(state);
                    if upgrade {
                        existing.upgrading.store(true, Ordering::Release);
                        upgrade_hub = Some(existing.clone());
                    }
                    (existing, rx)
                } else {
                    drop(state);
                    let (hub, rx) = spawn_hub(self.clone(), key.clone(), subscriber_id, resources)?;
                    map.insert(key.clone(), hub.clone());
                    (hub, rx)
                }
            } else {
                let (hub, rx) = spawn_hub(self.clone(), key.clone(), subscriber_id, resources)?;
                map.insert(key.clone(), hub.clone());
                (hub, rx)
            }
        };
        if let Some(hub) = upgrade_hub {
            hub.notify(HubSignal::Upgrade);
            hub.shutdown_socket();
        }
        Ok((
            CatalogWatch {
                key,
                subscriber_id,
                hub,
            },
            rx,
        ))
    }
}

fn spawn_hub(
    link: HostLink,
    key: HubKey,
    subscriber_id: u64,
    resources: bool,
) -> io::Result<(Arc<SharedHub>, flume::Receiver<CatalogEvent>)> {
    let (signal_tx, signals) = mpsc::channel();
    let mut initial_state = HubState::new(resources);
    let (rx, _) = initial_state.subscribe(subscriber_id, resources);
    let hub = Arc::new(SharedHub {
        state: Mutex::new(initial_state),
        socket: Mutex::new(None),
        signal: Mutex::new(signal_tx),
        upgrading: AtomicBool::new(false),
    });
    let worker_hub = hub.clone();
    thread::Builder::new()
        .name("ox-host-catalog".into())
        .spawn(move || run_hub(link, key, worker_hub, signals))?;
    Ok((hub, rx))
}

fn run_hub(link: HostLink, key: HubKey, hub: Arc<SharedHub>, signals: mpsc::Receiver<HubSignal>) {
    let emit = |event: CatalogEvent| -> io::Result<()> {
        if hub.state.lock().unwrap().broadcast(event) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "catalog watch closed",
            ))
        }
    };
    let read = |resources: bool| -> io::Result<()> {
        let ((mut input, mut stream, caps, _), host) = link.handshake_with_host()?;
        let host_name = host.and_then(|host| host.name);
        {
            let state = hub.state.lock().unwrap();
            if state.closed || state.resources != resources {
                return Ok(());
            }
            *hub.socket.lock().unwrap() = Some(stream.try_clone()?);
        }
        // An installed host can outlive its original desktop binary.
        let request = if caps.iter().any(|cap| cap == "live_catalog") {
            Client::WatchCatalog
        } else {
            Client::Subscribe {
                scope: None,
                after: None,
                terminal: false,
            }
        };
        write_frame(&mut stream, &request)?;
        if resources && caps.iter().any(|cap| cap == "host_status") {
            write_frame(&mut stream, &Client::WatchHost)?;
        }
        let history = resources && caps.iter().any(|c| c == "handoff_history");
        if history {
            write_frame(
                &mut stream,
                &Client::WatchHandoffReads {
                    proof: super::history::broker_key(&link)?,
                },
            )?;
        }
        let stream = Arc::new(Mutex::new(stream));
        let defines = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECTS);
        // The sidebar asks for the defined projects even without resources.
        let has_projects = caps.iter().any(|c| c == "project_directory") && (resources || defines);
        let request_projects = |stream: &mut UnixStream| {
            write_frame(
                stream,
                &Client::Discover {
                    id: "projects".into(),
                    projects: Some(ox_desk_core::host_protocol::ProjectQuery::List),
                },
            )
        };
        if resources && !caps.iter().any(|c| c == "host_status") {
            emit(CatalogEvent::NoHostStatus)?;
        }
        let mut pending_projects = has_projects;
        let mut project_refresh = std::time::Instant::now();
        if has_projects {
            request_projects(&mut stream.lock().unwrap())?;
        } else if resources {
            emit(CatalogEvent::Projects(None))?;
        }
        if !defines || !has_projects {
            emit(CatalogEvent::Defined(None))?;
        }
        loop {
            match read_frame(&mut input)? {
                Server::RelayHandoffRead {
                    token,
                    transfer,
                    target_host,
                    page,
                } if history => {
                    super::history::relay(
                        stream.clone(),
                        link.clone(),
                        token,
                        target_host,
                        transfer,
                        page,
                    )?;
                }
                Server::HostStatus { host } => {
                    emit(CatalogEvent::Host(host))?;
                    if has_projects
                        && !pending_projects
                        && project_refresh.elapsed() >= Duration::from_secs(25)
                    {
                        request_projects(&mut stream.lock().unwrap())?;
                        pending_projects = true;
                        project_refresh = std::time::Instant::now();
                    }
                }
                Server::DiscoveredEnd { id, directory, .. }
                    if pending_projects && id == "projects" =>
                {
                    pending_projects = false;
                    if defines {
                        emit(CatalogEvent::Defined(Some(
                            crate::defined::Defined::listed(directory.clone(), &caps),
                        )))?;
                    }
                    if resources {
                        emit(CatalogEvent::Projects(directory))?;
                    }
                }
                Server::Snapshot { scopes, .. } => {
                    ox_desk_core::live_catalog::decode_snapshot(scopes, |event| {
                        emit(CatalogEvent::from_live(event, &host_name))
                    })?;
                }
                Server::Delta {
                    scope,
                    changes,
                    cursor,
                } => {
                    ox_desk_core::live_catalog::decode_delta(scope, cursor, changes, |event| {
                        emit(CatalogEvent::from_live(event, &host_name))
                    })?;
                }
                Server::Error { message, .. } => return Err(io::Error::other(message)),
                _ => (),
            }
        }
    };
    let mut pause = FIRST_PAUSE;
    loop {
        let resources = {
            let mut map = hubs().lock().unwrap();
            let mut state = hub.state.lock().unwrap();
            if state.closed || state.subscribers.is_empty() {
                state.closed = true;
                if map.get(&key).is_some_and(|entry| Arc::ptr_eq(entry, &hub)) {
                    map.remove(&key);
                }
                break;
            }
            state.resources
        };
        let started = std::time::Instant::now();
        let outcome = read(resources);
        hub.socket.lock().unwrap().take();
        if hub.upgrading.swap(false, Ordering::AcqRel) {
            let mut stopped = false;
            while let Ok(signal) = signals.try_recv() {
                if matches!(signal, HubSignal::Stop) {
                    stopped = true;
                }
            }
            if stopped {
                continue;
            }
            pause = FIRST_PAUSE;
            continue;
        }
        if let Err(error) = outcome
            && !hub
                .state
                .lock()
                .unwrap()
                .broadcast(CatalogEvent::Disconnected(error.kind()))
        {
            continue;
        }
        let (wait, next) = watch_pause(pause, started.elapsed(), link.remote().is_some());
        match signals.recv_timeout(wait) {
            Ok(HubSignal::Upgrade) => {
                hub.upgrading.store(false, Ordering::Release);
                pause = FIRST_PAUSE;
            }
            Ok(HubSignal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => pause = next,
        }
    }
}

const FIRST_PAUSE: Duration = Duration::from_millis(300);

/// How long to wait before watching a host again, and the wait after that
/// one. A watch that `held` was a working connection, so its end is a new
/// interruption: it is retried after the first, short pause, whatever the
/// pause had grown to while the host was away.
fn watch_pause(pause: Duration, held: Duration, remote: bool) -> (Duration, Duration) {
    let wait = if held > Duration::from_secs(15) {
        FIRST_PAUSE
    } else {
        pause
    };
    let most = Duration::from_secs(if remote { 30 } else { 5 });
    (wait, (wait * 2).min(most))
}

#[cfg(test)]
mod pause_tests {
    use super::*;

    #[test]
    fn a_watch_that_held_is_retried_at_once_and_one_that_did_not_backs_off() {
        let failed = Duration::from_secs(1);
        let (mut wait, mut next) = watch_pause(FIRST_PAUSE, failed, true);
        assert_eq!(wait, FIRST_PAUSE);
        for _ in 0..12 {
            (wait, next) = watch_pause(next, failed, true);
        }
        assert_eq!(
            (wait, next),
            (Duration::from_secs(30), Duration::from_secs(30))
        );
        // The host came back, the watch ran for an hour, and then it dropped.
        let (wait, next) = watch_pause(next, Duration::from_secs(3600), true);
        assert_eq!((wait, next), (FIRST_PAUSE, FIRST_PAUSE * 2));
        // A host on this machine is never waited for longer than 5 seconds.
        assert_eq!(
            watch_pause(Duration::from_secs(4), failed, false),
            (Duration::from_secs(4), Duration::from_secs(5))
        );
    }

    fn test_scope(path: &str) -> Scope {
        Scope {
            project: PathBuf::from(path),
            route: Route::codex_api("default".into()),
        }
    }

    fn test_view(id: &str, title: &str) -> SessionView {
        SessionView {
            id: id.into(),
            title: title.into(),
            parent: None,
            status: "idle".into(),
            updated_at: 1,
            capabilities: Vec::new(),
            detail: serde_json::json!({}),
        }
    }

    #[test]
    fn shared_hub_replays_live_snapshot_and_filters_resource_events() {
        let mut state = HubState::new(true);
        let (rx_res, upgrade) = state.subscribe(1, true);
        assert!(!upgrade);

        let scope = test_scope("/tmp/project-a");
        assert!(
            state.broadcast(CatalogEvent::Host(ox_desk_core::host_protocol::HostInfo {
                subscription_limits: Default::default(),
                subscription_usage: None,
                mode_policy: None,
                resources: None,
                labels: Vec::new(),
                id: Some("host-1".into()),
                name: Some("Alpha".into()),
                version: "0.1.0".into(),
                epoch: "e1".into(),
            }))
        );
        assert!(state.broadcast(CatalogEvent::Projects(None)));
        assert!(state.broadcast(CatalogEvent::Defined(None)));
        assert!(state.broadcast(CatalogEvent::Reset));
        assert!(state.broadcast(CatalogEvent::Replace(
            scope.clone(),
            vec![test_view("s1", "First"), test_view("s2", "Second")],
        )));
        assert!(state.broadcast(CatalogEvent::Update(
            scope.clone(),
            test_view("s2", "Second updated"),
        )));
        assert!(state.broadcast(CatalogEvent::Archived(
            scope.clone(),
            HashSet::from(["s1".into()]),
        )));
        assert!(state.broadcast(CatalogEvent::Waiting(
            scope.clone(),
            HashSet::from(["s2".into()]),
        )));
        assert!(state.broadcast(CatalogEvent::DraftWaiting(scope.clone(), true)));
        assert!(
            state.broadcast(CatalogEvent::Notice(crate::app::notifications::Notice {
                host_name: Some("Alpha".into()),
                cursor: ox_desk_core::host_protocol::Cursor {
                    epoch: "e1".into(),
                    seq: 9,
                },
                scope: scope.clone(),
                thread: "s2".into(),
                title: "Second updated".into(),
                kind: ox_desk_core::host_protocol::NotificationKind::Finished,
                goal_reached: false,
                detail: String::new(),
                approval: None,
            }))
        );

        // Late window subscriber (`resources = false`) gets replayed catalog state
        // without resource-only events or stale one-shot notices.
        let (rx_window, upgrade) = state.subscribe(2, false);
        assert!(!upgrade);
        let replayed: Vec<_> = rx_window.try_iter().collect();
        assert!(replayed.iter().all(|e| !e.is_resource_only()));
        assert!(
            replayed
                .iter()
                .all(|e| !matches!(e, CatalogEvent::Notice(_)))
        );
        assert!(
            replayed
                .iter()
                .any(|e| matches!(e, CatalogEvent::Defined(None)))
        );
        assert!(replayed.iter().any(|e| matches!(e, CatalogEvent::Reset)));
        let rows = replayed.iter().find_map(|e| match e {
            CatalogEvent::Replace(s, rows) if s == &scope => Some(rows),
            _ => None,
        });
        let rows = rows.expect("replayed Replace for scope");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].title, "Second updated");

        // Subsequent HostStatus only wakes the `resources = true` subscriber.
        let _ = rx_res.try_iter().count();
        assert!(state.broadcast(CatalogEvent::NoHostStatus));
        assert!(matches!(rx_res.try_recv(), Ok(CatalogEvent::NoHostStatus)));
        assert!(rx_window.try_recv().is_err());

        // Subsequent catalog update reaches both subscribers.
        assert!(state.broadcast(CatalogEvent::Update(
            scope.clone(),
            test_view("s3", "Third"),
        )));
        assert!(matches!(rx_res.try_recv(), Ok(CatalogEvent::Update(_, _))));
        assert!(matches!(
            rx_window.try_recv(),
            Ok(CatalogEvent::Update(_, _))
        ));
    }

    #[test]
    fn shared_hub_requests_upgrade_when_resources_subscriber_joins_non_resources_hub() {
        let mut state = HubState::new(false);
        let (_rx_window, upgrade) = state.subscribe(1, false);
        assert!(!upgrade);
        assert!(!state.resources);

        let (_rx_fleet, upgrade) = state.subscribe(2, true);
        assert!(upgrade);
        assert!(state.resources);

        let (_rx_fleet_2, upgrade) = state.subscribe(3, true);
        assert!(!upgrade);
    }
}
