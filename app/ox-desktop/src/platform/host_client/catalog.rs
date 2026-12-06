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
                detail: notice.detail,
                approval: notice.approval,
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
                    let ((mut input, mut stream, caps, _), host) = link.handshake_with_host()?;
                    let host_name = host.and_then(|host| host.name);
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
                let mut pause = FIRST_PAUSE;
                loop {
                    let started = std::time::Instant::now();
                    if let Err(error) = read()
                        && tx.send(CatalogEvent::Disconnected(error.kind())).is_err()
                    {
                        break;
                    }
                    connection.lock().unwrap().take();
                    let (wait, next) =
                        watch_pause(pause, started.elapsed(), link.remote().is_some());
                    if cancelled.recv_timeout(wait) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                    pause = next;
                }
            })?;
        Ok((CatalogWatch { socket, cancel }, rx))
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
}
