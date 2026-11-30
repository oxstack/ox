use super::*;
use ox_desk_core::host_protocol::SessionView;
use std::sync::Mutex;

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
            }),
        }
    }
}
pub(crate) struct CatalogWatch {
    // Drop disconnects even a reader asleep on an idle socket.
    socket: Arc<Mutex<Option<UnixStream>>>,
    cancel: mpsc::Sender<()>,
}
impl Drop for CatalogWatch {
    fn drop(&mut self) {
        let _ = self.cancel.send(());
        if let Some(s) = self.socket.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl HostLink {
    pub(crate) fn watch_catalog(
        &self,
        resources: bool,
    ) -> io::Result<(CatalogWatch, flume::Receiver<CatalogEvent>)> {
        let link = self.clone();
        let (tx, rx) = flume::bounded(32);
        let (cancel, cancelled) = mpsc::channel();
        let socket = Arc::new(Mutex::new(None));
        let connection = socket.clone();
        thread::Builder::new()
            .name("ox-host-catalog".into())
            .spawn(move || {
                let read = || -> io::Result<()> {
                    let ((mut input, mut stream, caps, _), host_name) = link.named_handshake()?;
                    {
                        let mut active = connection.lock().unwrap();
                        if cancelled.try_recv() != Err(mpsc::TryRecvError::Empty) {
                            return Ok(());
                        }
                        *active = Some(stream.try_clone()?);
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
                    let emit = |event| tx.send(event).map_err(io::Error::other);
                    let defines = caps
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::PROJECTS);
                    let worker_rules = caps.iter().any(|c| c == crate::defined::WORKER_RULES);
                    let scratch = caps
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::SCRATCH);
                    // The sidebar asks for the defined projects even without resources.
                    let has_projects =
                        caps.iter().any(|c| c == "project_directory") && (resources || defines);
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
                                    let (projects, routes) = directory
                                        .as_ref()
                                        .map(|d| (d.projects.clone(), d.routes.clone()))
                                        .unwrap_or_default();
                                    emit(CatalogEvent::Defined(Some(crate::defined::Defined {
                                        projects,
                                        worker_rules,
                                        routes,
                                        scratch,
                                    })))?;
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
                                ox_desk_core::live_catalog::decode_delta(
                                    scope,
                                    cursor,
                                    changes,
                                    |event| emit(CatalogEvent::from_live(event, &host_name)),
                                )?;
                            }
                            Server::Error { message, .. } => return Err(io::Error::other(message)),
                            _ => (),
                        }
                    }
                };
                let mut pause = Duration::from_millis(300);
                loop {
                    let started = std::time::Instant::now();
                    if let Err(error) = read()
                        && tx.send(CatalogEvent::Disconnected(error.kind())).is_err()
                    {
                        break;
                    }
                    connection.lock().unwrap().take();
                    if cancelled.recv_timeout(pause) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                    pause = if started.elapsed() > Duration::from_secs(15) {
                        Duration::from_millis(300)
                    } else {
                        (pause * 2).min(Duration::from_secs(if link.remote().is_some() {
                            30
                        } else {
                            5
                        }))
                    };
                }
            })?;
        Ok((CatalogWatch { socket, cancel }, rx))
    }
}
