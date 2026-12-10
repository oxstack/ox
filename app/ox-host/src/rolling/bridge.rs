use super::{
    Backend, Pool,
    ownership::{self, Slot, Target},
    read_frame,
    views::{self, Views},
    write_frame,
};
use crate::{engine::Message, transport};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Client, Scope, Server},
    surface::Surface,
};
use std::{
    io::{self, BufReader},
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
    Request(Client),
    Reply(bool, Server),
    Closed,
}
struct Streams {
    public: UnixStream,
    local: UnixStream,
    remote: Option<UnixStream>,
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
fn reader<T: serde::de::DeserializeOwned + Send + 'static>(
    stream: &UnixStream,
    tx: SyncSender<Event>,
    wrap: impl Fn(T) -> Event + Send + 'static,
) -> io::Result<()> {
    let mut input = BufReader::new(stream.try_clone()?);
    thread::Builder::new()
        .name("session-host-reader".into())
        .spawn(move || {
            while let Ok(frame) = read_frame(&mut input) {
                if tx.send(wrap(frame)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Event::Closed);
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
fn serve(pool: Arc<Pool>, mut streams: Streams) -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(8);
    reader(&streams.public, tx.clone(), Event::Request)?;
    reader(&streams.local, tx.clone(), |r| Event::Reply(false, r))?;
    let mut version = None;
    let mut surface: Option<Surface> = None;
    let mut subscription: Option<Subscription> = None;
    let mut selected: Option<Arc<Backend>> = None;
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
            if let Some(generation) = latest
                && selected
                    .as_ref()
                    .is_none_or(|current| !Arc::ptr_eq(current, &generation))
            {
                // Reconnect through Hello after a private engine is replaced, so its
                // previous reader cannot publish packets in the new cursor epoch.
                if selected.is_some() {
                    break;
                }
                let mut remote = generation.connect()?;
                write_frame(&mut remote, &Client::Hello { version: protocol })?;
                if let Some(surface) = surface {
                    write_frame(&mut remote, &Client::Surface { surface })?;
                }
                if let Some(sub) = &subscription
                    && !matches!(
                        &event,
                        Event::Request(Client::Subscribe { .. } | Client::WatchCatalog)
                    )
                {
                    views.subscribe();
                    write_frame(&mut remote, &sub.frame())?;
                    write_frame(&mut streams.local, &sub.frame())?;
                }
                reader(&remote, tx.clone(), |r| Event::Reply(true, r))?;
                streams.remote = Some(remote);
                selected = Some(generation);
            }
        }
        match event {
            Event::Closed => break,
            Event::Selection => (),
            Event::Request(mut request) => {
                match &request {
                    Client::Hello { version: v } => {
                        version = Some(*v);
                        streams.public.set_read_timeout(None)?;
                    }
                    Client::Surface { surface: s } => surface = Some(*s),
                    Client::Subscribe {
                        scope, terminal, ..
                    } => subscription = Some(Subscription::Scope(scope.clone(), *terminal)),
                    Client::WatchCatalog => subscription = Some(Subscription::Catalog),
                    _ => (),
                }
                if let Some(backend) = &selected {
                    let remote = streams.remote.as_mut().unwrap();
                    match &mut request {
                        Client::Surface { .. } => write_frame(remote, &request)?,
                        Client::ListProcesses { id } => {
                            views.request_processes(id);
                            write_frame(remote, &request)?;
                        }
                        Client::WatchCatalog => {
                            views.subscribe();
                            write_frame(remote, &request)?;
                        }
                        Client::Subscribe { after, .. } => {
                            views.subscribe();
                            *after = None;
                            write_frame(remote, &request)?;
                        }
                        Client::Act {
                            scope,
                            action,
                            id,
                            approval,
                        } => {
                            let scope = crate::runtime::canonical_scope(scope.clone())?;
                            let owner = destination(
                                &pool,
                                Some(backend),
                                &scope,
                                action,
                                id,
                                approval.as_deref(),
                            )?;
                            if owner == Slot::Secondary {
                                write_frame(remote, &request)?;
                                continue;
                            }
                        }
                        Client::ReadLiveActivity { scope, thread }
                        | Client::TerminalPreview { scope, thread, .. }
                            if pool.owners.owner(
                                &crate::runtime::canonical_scope(scope.clone())?,
                                "native",
                                thread,
                            )? == Some(Slot::Secondary) =>
                        {
                            write_frame(remote, &request)?;
                            continue;
                        }
                        _ => (),
                    }
                } else if let Client::Act {
                    scope,
                    action,
                    id,
                    approval,
                } = &mut request
                    && must_pin(action)
                {
                    let scope = crate::runtime::canonical_scope(scope.clone())?;
                    if destination(&pool, None, &scope, action, id, approval.as_deref())?
                        != Slot::Primary
                    {
                        return Err(io::Error::other("The conversation owner is reconnecting"));
                    }
                }
                write_frame(&mut streams.local, &request)?;
            }
            Event::Reply(remote, frame) => {
                if let Some(backend) = &selected {
                    for public in views.incoming(&pool, backend, remote, frame)? {
                        write_frame(&mut streams.public, &public)?;
                    }
                } else {
                    if let Server::Opened { scope, thread, .. } = &frame {
                        pool.owners.bind(scope, "native", thread, Slot::Primary)?;
                    }
                    write_frame(&mut streams.public, &frame)?;
                }
            }
        }
    }
    Ok(())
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
