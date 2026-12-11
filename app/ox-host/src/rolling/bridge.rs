//! One public connection, served by the engines whose protocol it speaks.
//!
//! A client whose hello both engines accept sees one merged host. A client only
//! the primary accepts is served by the primary alone, and new conversations from
//! it start there. A client only the selected release accepts, such as a Desktop
//! that updated before the primary retired, is passed through to that release
//! byte for byte: the primary never parses a newer protocol's frames.
use super::{
    Backend, Pool,
    ownership::{self, Slot, Target},
    read_first_line, read_line,
    views::{self, Views},
    write_frame,
};
use crate::{engine::Message, transport};
use ox_desk_core::{
    actions::Action,
    host_protocol::{self as wire, Client, Scope, Server},
    origin::ParentCall,
    surface::Surface,
};
use std::{
    io::{self, BufReader, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread,
    time::Duration,
};

pub(super) enum Event {
    Selection,
    Request(Vec<u8>),
    Reply(bool, Vec<u8>),
    /// `None` is the public connection, `Some(remote)` an engine.
    Closed(Option<bool>),
}
pub(super) struct Streams {
    pub(super) public: UnixStream,
    pub(super) local: UnixStream,
    pub(super) remote: Option<UnixStream>,
}
impl Drop for Streams {
    fn drop(&mut self) {
        for s in [&self.public, &self.local]
            .into_iter()
            .chain(self.remote.as_ref())
        {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}
fn reader(
    stream: &UnixStream,
    tx: SyncSender<Event>,
    side: Option<bool>,
    wrap: impl Fn(Vec<u8>) -> Event + Send + 'static,
) -> io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    thread::Builder::new()
        .name("session-host-reader".into())
        .spawn(move || {
            while let Ok(frame) = read_line(&mut input) {
                if tx.send(wrap(frame)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Event::Closed(side));
        })?;
    Ok(())
}
#[derive(Clone)]
enum Subscription {
    Scope(Option<Scope>, bool),
    Catalog,
}
impl Subscription {
    fn frame(&self) -> Client {
        match self {
            Self::Scope(scope, terminal) => Client::Subscribe {
                scope: scope.clone(),
                terminal: *terminal,
                after: None,
            },
            Self::Catalog => Client::WatchCatalog,
        }
    }
}

enum Mode {
    /// Before the client's hello.
    Waiting,
    /// The primary alone: no release is selected, or it refused this client.
    Local,
    /// Both engines, merged.
    Merged(Arc<Backend>),
    /// The selected release alone, unparsed.
    Remote,
}

pub(super) fn attach(
    pool: Arc<Pool>,
    public: UnixStream,
    id: u64,
    engine: SyncSender<Message>,
) -> io::Result<()> {
    transport::same_user(&public)?;
    public.set_read_timeout(Some(Duration::from_secs(10)))?;
    public.set_write_timeout(Some(Duration::from_secs(10)))?;
    let (local, actor) = UnixStream::pair()?;
    transport::attach(actor, id, engine)?;
    thread::Builder::new()
        .name("session-host-bridge".into())
        .spawn(move || {
            pool.bridges
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = serve(
                pool.clone(),
                Streams {
                    public,
                    local,
                    remote: None,
                },
            ) {
                ox_host_service::errlog::record(&format!("Session routing: {e}"));
            }
            pool.bridges
                .fetch_sub(1, std::sync::atomic::Ordering::Release);
        })?;
    Ok(())
}

/// Say hello to the selected release. `None` when it refuses this protocol version.
fn greet(
    pool: &Pool,
    backend: &Backend,
    version: u32,
) -> io::Result<Option<(UnixStream, Vec<u8>)>> {
    let mut remote = match backend.connect() {
        Ok(remote) => remote,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            pool.revive()?;
            backend.connect()?
        }
        Err(e) => return Err(e),
    };
    remote.set_read_timeout(Some(Duration::from_secs(10)))?;
    write_frame(&mut remote, &Client::Hello { version })?;
    let hello = read_first_line(&mut remote)?;
    remote.set_read_timeout(None)?;
    match serde_json::from_slice::<Server>(&hello) {
        Ok(Server::Hello { .. }) => Ok(Some((remote, hello))),
        Ok(Server::Error { .. }) => Ok(None),
        _ => Err(io::Error::other("The selected host release did not answer")),
    }
}

fn write_raw(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes)
}

pub(super) fn serve(pool: Arc<Pool>, mut streams: Streams) -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(8);
    reader(&streams.public, tx.clone(), None, Event::Request)?;
    reader(&streams.local, tx.clone(), Some(false), |r| {
        Event::Reply(false, r)
    })?;
    let mut mode = Mode::Waiting;
    let mut version = None;
    let mut surface: Option<Surface> = None;
    let mut subscription: Option<Subscription> = None;
    // The selection this connection last considered, accepted or not.
    let mut seen: Option<Arc<Backend>> = None;
    let mut views = Views::new();
    let listener = Arc::new(tx.clone());
    {
        let mut listeners = pool.listeners.lock().unwrap_or_else(|p| p.into_inner());
        listeners.retain(|weak| weak.strong_count() > 0);
        listeners.push(Arc::downgrade(&listener));
    }
    for event in rx {
        if let Some(protocol) = version {
            let latest = pool
                .selected
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let changed = match (&latest, &seen) {
                (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                (None, None) => false,
                _ => true,
            };
            if changed {
                // Reconnect through hello after a private engine is replaced, so its
                // previous reader cannot publish packets in the new cursor epoch.
                if matches!(mode, Mode::Merged(_) | Mode::Remote) {
                    break;
                }
                seen = latest.clone();
                if let Some(generation) = latest {
                    match greet(&pool, &generation, protocol) {
                        Ok(Some((mut remote, _))) => {
                            if let Some(surface) = surface {
                                write_frame(&mut remote, &Client::Surface { surface })?;
                            }
                            if let Some(sub) = &subscription
                                && !matches!(
                                    &event,
                                    Event::Request(bytes)
                                        if matches!(
                                            serde_json::from_slice(bytes),
                                            Ok(Client::Subscribe { .. } | Client::WatchCatalog)
                                        )
                                )
                            {
                                views.subscribe();
                                write_frame(&mut remote, &sub.frame())?;
                                write_frame(&mut streams.local, &sub.frame())?;
                            }
                            reader(&remote, tx.clone(), Some(true), |r| Event::Reply(true, r))?;
                            streams.remote = Some(remote);
                            mode = Mode::Merged(generation);
                        }
                        Ok(None) => (),
                        Err(e) => ox_host_service::errlog::record(&format!(
                            "Session routing: the selected release is unavailable: {e}"
                        )),
                    }
                }
            }
        }
        match event {
            Event::Closed(None) => break,
            Event::Closed(Some(false)) if matches!(mode, Mode::Remote) => (),
            Event::Closed(_) => break,
            Event::Selection => (),
            Event::Request(bytes) => {
                if matches!(mode, Mode::Remote) {
                    write_raw(streams.remote.as_mut().unwrap(), &bytes)?;
                    continue;
                }
                let Ok(mut request) = serde_json::from_slice::<Client>(&bytes) else {
                    // The primary answers a frame it cannot read, as it always has.
                    write_raw(&mut streams.local, &bytes)?;
                    continue;
                };
                match &request {
                    Client::Hello { version: v } if version.is_none() => {
                        version = Some(*v);
                        streams.public.set_read_timeout(None)?;
                        seen = pool
                            .selected
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        let remote = match &seen {
                            Some(backend) => greet(&pool, backend, *v).unwrap_or_else(|e| {
                                ox_host_service::errlog::record(&format!(
                                    "Session routing: the selected release is unavailable: {e}"
                                ));
                                None
                            }),
                            None => None,
                        };
                        let backend = seen.clone();
                        match (wire::negotiate(*v).is_some(), remote, backend) {
                            (true, Some((remote, _)), Some(backend)) => {
                                reader(&remote, tx.clone(), Some(true), |r| Event::Reply(true, r))?;
                                streams.remote = Some(remote);
                                mode = Mode::Merged(backend);
                                write_raw(&mut streams.local, &bytes)?;
                            }
                            (false, Some((remote, hello)), Some(_)) => {
                                write_raw(&mut streams.public, &hello)?;
                                reader(&remote, tx.clone(), Some(true), |r| Event::Reply(true, r))?;
                                streams.remote = Some(remote);
                                let _ = streams.local.shutdown(Shutdown::Both);
                                mode = Mode::Remote;
                            }
                            _ => {
                                mode = Mode::Local;
                                write_raw(&mut streams.local, &bytes)?;
                            }
                        }
                        continue;
                    }
                    Client::Surface { surface: s } => surface = Some(*s),
                    Client::Subscribe {
                        scope, terminal, ..
                    } => subscription = Some(Subscription::Scope(scope.clone(), *terminal)),
                    Client::WatchCatalog => subscription = Some(Subscription::Catalog),
                    _ => (),
                }
                let backend = match &mode {
                    Mode::Merged(backend) => Some(backend.clone()),
                    _ => None,
                };
                match route(&pool, backend.as_deref(), &mut views, &mut request)? {
                    Route::Local => write_frame(&mut streams.local, &request)?,
                    Route::Remote => write_frame(streams.remote.as_mut().unwrap(), &request)?,
                    Route::Both => {
                        write_frame(streams.remote.as_mut().unwrap(), &request)?;
                        write_frame(&mut streams.local, &request)?;
                    }
                    Route::Refuse(reply) => write_frame(&mut streams.public, &reply)?,
                    Route::Unchanged => write_raw(&mut streams.local, &bytes)?,
                }
            }
            Event::Reply(remote, bytes) => match &mode {
                Mode::Remote if remote => write_raw(&mut streams.public, &bytes)?,
                Mode::Remote => (),
                Mode::Merged(backend) => match serde_json::from_slice::<Server>(&bytes) {
                    Ok(frame) => {
                        for public in views.incoming(&pool, backend, remote, frame)? {
                            write_frame(&mut streams.public, &public)?;
                        }
                    }
                    Err(_) if !remote => write_raw(&mut streams.public, &bytes)?,
                    Err(_) => (),
                },
                _ if remote => (),
                _ => {
                    // Only an opening needs reading here, and it is small: a path, a
                    // route and two IDs. Snapshots and timelines pass unparsed.
                    if bytes.len() <= 16 * 1024
                        && let Ok(Server::Opened { scope, thread, .. }) =
                            serde_json::from_slice::<Server>(&bytes)
                    {
                        pool.owners.bind(&scope, "native", &thread, Slot::Primary)?;
                    }
                    write_raw(&mut streams.public, &bytes)?;
                }
            },
        }
    }
    Ok(())
}

enum Route {
    Local,
    Remote,
    Both,
    Refuse(Box<Server>),
    /// To the primary as the client sent it.
    Unchanged,
}

fn route(
    pool: &Pool,
    backend: Option<&Backend>,
    views: &mut Views,
    request: &mut Client,
) -> io::Result<Route> {
    let remote = |slot: Slot| {
        if slot == Slot::Secondary {
            Route::Remote
        } else {
            Route::Local
        }
    };
    let Some(backend) = backend else {
        // No second engine on this connection. Never send a request that belongs to
        // the other release to the primary: a job number or approval would resolve
        // to a different worker there.
        return Ok(match request {
            Client::Act {
                scope,
                action,
                id,
                approval,
            } if must_pin(action) => {
                let scope = crate::runtime::canonical_scope(scope.clone())?;
                if destination(pool, None, &scope, action, id, approval.as_deref())?
                    != Slot::Primary
                {
                    return Ok(Route::Refuse(Box::new(Server::Error {
                        id: Some(id.clone()),
                        message: RECONNECTING.into(),
                    })));
                }
                Route::Unchanged
            }
            Client::WorkerLaunch { id, caller, .. } => {
                match pool.owners.bind_gateway(caller, Slot::Primary)? {
                    Slot::Primary => Route::Unchanged,
                    Slot::Secondary => Route::Refuse(reconnecting(id)),
                }
            }
            Client::WorkerCall { id, caller, call } => {
                if caller_owner(pool, caller, call)? == Slot::Secondary {
                    Route::Refuse(reconnecting(id))
                } else {
                    Route::Unchanged
                }
            }
            Client::MessageSession { id, thread, .. }
                if pool.owners.thread_owner(thread)? == Some(Slot::Secondary) =>
            {
                Route::Refuse(reconnecting(id))
            }
            _ => Route::Unchanged,
        });
    };
    Ok(match request {
        Client::Surface { .. } => Route::Both,
        Client::ListProcesses { id } => {
            views.request_processes(id);
            Route::Both
        }
        Client::FleetSummary { id } => {
            views.request_fleet(id);
            Route::Both
        }
        Client::WatchCatalog => {
            views.subscribe();
            Route::Both
        }
        Client::Subscribe { after, .. } => {
            views.subscribe();
            *after = None;
            Route::Both
        }
        Client::Act {
            scope,
            action,
            id,
            approval,
        } => {
            let scope = crate::runtime::canonical_scope(scope.clone())?;
            remote(destination(
                pool,
                Some(backend),
                &scope,
                action,
                id,
                approval.as_deref(),
            )?)
        }
        Client::ReadLiveActivity { scope, thread }
        | Client::TerminalPreview { scope, thread, .. } => remote(
            pool.owners
                .owner(
                    &crate::runtime::canonical_scope(scope.clone())?,
                    "native",
                    thread,
                )?
                .unwrap_or(Slot::Primary),
        ),
        Client::MessageSession { thread, .. } => {
            remote(pool.owners.thread_owner(thread)?.unwrap_or(Slot::Primary))
        }
        // A gateway's workers stay in one ledger, so its job numbers stay unambiguous.
        // Its first worker starts where new conversations start.
        Client::WorkerLaunch { caller, .. } => {
            remote(pool.owners.bind_gateway(caller, backend.admission)?)
        }
        Client::WorkerCall { caller, call, .. } => remote(caller_owner(pool, caller, call)?),
        _ => Route::Local,
    })
}

fn caller_owner(
    pool: &Pool,
    caller: &ox_desk_core::origin::ExternalCaller,
    call: &ParentCall,
) -> io::Result<Slot> {
    let thread = match call {
        ParentCall::MessageSession { thread, .. } => Some(thread.as_str()),
        ParentCall::ReadThread {
            session: Some(thread),
            ..
        } => Some(thread.as_str()),
        _ => None,
    };
    if let Some(thread) = thread
        && let Some(owner) = pool.owners.thread_owner(thread)?
    {
        return Ok(owner);
    }
    Ok(pool.owners.gateway_owner(caller)?.unwrap_or(Slot::Primary))
}

const RECONNECTING: &str = "The OX host release that runs this work is reconnecting. Try again.";

fn reconnecting(id: &str) -> Box<Server> {
    Box::new(Server::WorkerReply {
        id: id.to_owned(),
        result: None,
        error: Some(RECONNECTING.into()),
    })
}

fn must_pin(action: &Action) -> bool {
    matches!(
        action,
        Action::SendText(..)
            | Action::SendImages(..)
            | Action::Submit(_)
            | Action::ForkThread(_)
            | Action::PaletteCommand(..)
            | Action::NativeCommand(..)
            | Action::AnswerAsk(..)
            | Action::AnswerQuestions(..)
            | Action::AnswerOpenCodeQuestions(..)
            | Action::StartWorker(_)
            | Action::StartHandoff(_)
    )
}
fn destination(
    pool: &Pool,
    backend: Option<&Backend>,
    scope: &Scope,
    action: &mut Action,
    id: &str,
    approval: Option<&str>,
) -> io::Result<Slot> {
    let new = backend.map_or(Slot::Primary, |b| b.admission);
    if must_pin(action) && crate::action_journal::Journal::exists(&pool.state, scope, id)? {
        return pool.owners.bind(scope, "request", id, Slot::Primary);
    }
    let preferred = match ownership::target(action) {
        Target::Draft => new,
        Target::Scope => Slot::Primary,
        Target::Conversation(thread) => pool
            .owners
            .owner(scope, "native", thread)?
            .unwrap_or(Slot::Primary),
        Target::Approval(ask) => match approval
            .map(|t| pool.owners.owner(scope, "approval", t))
            .transpose()?
            .flatten()
        {
            Some(Slot::Secondary) => match views::native_id(ask) {
                None => Slot::Primary,
                Some(native) => {
                    match action {
                        Action::AnswerAsk(ask, _)
                        | Action::AnswerQuestions(ask, _)
                        | Action::AnswerOpenCodeQuestions(ask, _) => *ask = native,
                        _ => unreachable!(),
                    }
                    Slot::Secondary
                }
            },
            _ => Slot::Primary,
        },
    };
    if must_pin(action) {
        pool.owners.bind(scope, "request", id, preferred)
    } else {
        Ok(preferred)
    }
}
