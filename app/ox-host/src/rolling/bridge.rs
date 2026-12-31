//! One public connection, served by the engines whose protocol it speaks.
//!
//! A client whose hello both engines accept sees one merged host. A client only
//! the primary accepts is served by the primary alone, and new conversations from
//! it start there. A client only the selected release accepts, such as a Desktop
//! that updated before the primary retired, is passed through to that release
//! byte for byte: the primary never parses a newer protocol's frames.
//!
//! A merged connection outlives the second engine: while it is unreachable, its
//! conversations answer that they are reconnecting, and the connection greets it
//! again. A new selection replaces it in place.
use super::{
    Backend, Pool, absorb,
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
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Peer {
    Public,
    Local,
    /// The n-th connection to the second engine. A replaced one's frames are stale.
    Remote(u64),
}
pub(super) enum Event {
    Selection,
    /// Greet the selected engine again after it was unreachable.
    Retry,
    Request(ox_desk_core::asks::ZeroizingBytes),
    Reply(Peer, Vec<u8>),
    Closed(Peer),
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
    peer: Peer,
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
            let _ = tx.send(Event::Closed(peer));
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
    fn primary_only(&self) -> bool {
        matches!(self, Self::Scope(Some(scope), _) if primary_only(scope))
    }
}

/// OpenCode keeps one controller per project partition, shared by both engines'
/// host ID, so its routes stay with the primary during an update: the second
/// engine never opens one, and has no OpenCode state to hand over.
pub(super) fn primary_only(scope: &Scope) -> bool {
    scope.route.runtime == ox_desk_core::runtime::Runtime::OpenCode
}

enum Mode {
    /// Before the client's hello.
    Waiting,
    /// The primary alone: no release is selected, or it refused this client.
    Local,
    /// Both engines, merged. The second one may be unreachable for a while.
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

struct RemoteGreeting {
    stream: UnixStream,
    hello: Vec<u8>,
    capabilities: Vec<String>,
    accepts_capabilities: bool,
}

/// Say hello to the selected release. `None` when it refuses this protocol version.
fn greet(pool: &Pool, backend: &Backend, version: u32) -> io::Result<Option<RemoteGreeting>> {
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
        Ok(Server::Hello {
            version: selected,
            capabilities,
            ..
        }) => {
            let accepts_capabilities = wire::accepts_client_capabilities(selected, &capabilities);
            Ok(Some(RemoteGreeting {
                stream: remote,
                hello,
                capabilities,
                accepts_capabilities,
            }))
        }
        Ok(Server::Error { .. }) => Ok(None),
        _ => Err(io::Error::other("The selected host release did not answer")),
    }
}

fn write_raw(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes)
}

/// The engine a connection should merge, if any: none while it waits to retire.
fn selection(pool: &Pool) -> Option<Arc<Backend>> {
    pool.current().filter(|b| !b.absorb)
}

fn same(a: &Option<Arc<Backend>>, b: &Option<Arc<Backend>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);

struct Connection {
    pool: Arc<Pool>,
    tx: SyncSender<Event>,
    streams: Streams,
    mode: Mode,
    version: Option<u32>,
    client_capabilities: Option<Client>,
    remote_accepts_capabilities: bool,
    surface: Option<Surface>,
    /// The relay registration for handoff history reads, sent to both engines.
    handoff_reads: Option<Client>,
    subscription: Option<Subscription>,
    /// The selection this connection last considered, accepted or not.
    seen: Option<Arc<Backend>>,
    /// The selected engine refused this client's protocol version.
    refused: bool,
    views: Views,
    epoch: u64,
    retry: Arc<AtomicBool>,
    delay: Duration,
}

pub(super) fn serve(pool: Arc<Pool>, streams: Streams) -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(8);
    reader(&streams.public, tx.clone(), Peer::Public, |r| {
        Event::Request(ox_desk_core::asks::ZeroizingBytes(r))
    })?;
    reader(&streams.local, tx.clone(), Peer::Local, |r| {
        Event::Reply(Peer::Local, r)
    })?;
    let listener = Arc::new(tx.clone());
    {
        let mut listeners = pool.listeners.lock().unwrap_or_else(|p| p.into_inner());
        listeners.retain(|weak| weak.strong_count() > 0);
        listeners.push(Arc::downgrade(&listener));
    }
    let mut connection = Connection {
        pool,
        tx,
        streams,
        mode: Mode::Waiting,
        version: None,
        client_capabilities: None,
        remote_accepts_capabilities: false,
        surface: None,
        handoff_reads: None,
        subscription: None,
        seen: None,
        refused: false,
        views: Views::new(),
        epoch: 0,
        retry: Default::default(),
        delay: FIRST_RETRY,
    };
    let result = connection.run(rx);
    if let Mode::Merged(backend) = &connection.mode {
        connection.views.keep(&connection.pool, backend);
    }
    drop(listener);
    result
}

impl Connection {
    fn run(&mut self, rx: mpsc::Receiver<Event>) -> io::Result<()> {
        for event in rx {
            let retry = matches!(event, Event::Retry);
            // A request goes to the engines selected now. A replaced engine is
            // swapped in place first, so the request is not lost with it.
            if matches!(event, Event::Request(_))
                && !matches!(self.mode, Mode::Remote)
                && self.version.is_some()
            {
                self.follow(false)?;
            }
            match event {
                Event::Closed(Peer::Public) => break,
                Event::Closed(Peer::Local) if matches!(self.mode, Mode::Remote) => (),
                Event::Closed(Peer::Local) => break,
                Event::Closed(Peer::Remote(n)) if n == self.epoch => match &self.mode {
                    Mode::Remote => break,
                    Mode::Merged(backend) => {
                        let backend = backend.clone();
                        self.streams.remote = None;
                        self.remote_accepts_capabilities = false;
                        let (frames, resubscribe_local) =
                            self.views.drop_remote(&self.pool, &backend)?;
                        for frame in frames {
                            write_frame(&mut self.streams.public, &frame)?;
                        }
                        if resubscribe_local && let Some(sub) = &self.subscription {
                            self.views.subscribe(false);
                            write_frame(&mut self.streams.local, &sub.frame())?;
                        }
                        self.schedule_retry();
                    }
                    _ => (),
                },
                Event::Closed(Peer::Remote(_)) | Event::Selection | Event::Retry => (),
                Event::Request(bytes) => self.request(bytes)?,
                Event::Reply(peer, bytes) => self.reply(peer, bytes)?,
            }
            // A connection served only by the selected release forwards what it
            // has before it closes for a new hello.
            if self.version.is_some() && !self.follow(retry)? {
                break;
            }
        }
        Ok(())
    }

    fn schedule_retry(&mut self) {
        if self.retry.swap(true, Ordering::AcqRel) {
            return;
        }
        let (tx, pending, delay) = (self.tx.clone(), self.retry.clone(), self.delay);
        self.delay = (self.delay * 2).min(LAST_RETRY);
        thread::spawn(move || {
            thread::sleep(delay);
            pending.store(false, Ordering::Release);
            let _ = tx.send(Event::Retry);
        });
    }

    /// Greet the selected engine on a new connection of its own.
    fn connect(&mut self, backend: &Backend) -> io::Result<Option<UnixStream>> {
        let version = self.version.unwrap_or(wire::VERSION);
        match greet(&self.pool, backend, version) {
            Ok(Some(RemoteGreeting {
                stream: remote,
                capabilities,
                accepts_capabilities,
                ..
            })) => {
                self.remote_accepts_capabilities = accepts_capabilities;
                self.views.set_engine_capabilities(true, &capabilities);
                self.epoch += 1;
                let epoch = self.epoch;
                reader(&remote, self.tx.clone(), Peer::Remote(epoch), move |r| {
                    Event::Reply(Peer::Remote(epoch), r)
                })?;
                self.delay = FIRST_RETRY;
                Ok(Some(remote))
            }
            Ok(None) => {
                self.refused = true;
                Ok(None)
            }
            Err(e) => {
                ox_host_service::errlog::record(&format!(
                    "Session routing: the selected release is unavailable: {e}"
                ));
                self.schedule_retry();
                Ok(None)
            }
        }
    }

    /// Start merging `backend`: both engines send this client's view again.
    fn merge(&mut self, backend: Arc<Backend>, mut remote: UnixStream) -> io::Result<()> {
        if self.remote_accepts_capabilities
            && let Some(caps) = &self.client_capabilities
        {
            write_frame(&mut remote, caps)?;
        }
        if let Some(surface) = self.surface {
            write_frame(&mut remote, &Client::Surface { surface })?;
        }
        if let Some(watch) = &self.handoff_reads {
            write_frame(&mut remote, watch)?;
        }
        if let Some(sub) = &self.subscription {
            self.views.subscribe(!sub.primary_only());
            if !sub.primary_only() {
                write_frame(&mut remote, &sub.frame())?;
            }
            write_frame(&mut self.streams.local, &sub.frame())?;
        }
        if let Some(old) = self.streams.remote.replace(remote) {
            let _ = old.shutdown(Shutdown::Both);
        }
        self.mode = Mode::Merged(backend);
        Ok(())
    }

    /// Follow a new selection, or greet the selected engine again. `false` when
    /// the connection must close: a client served only by the selected release
    /// says hello again to whatever serves it next.
    fn follow(&mut self, retry: bool) -> io::Result<bool> {
        let latest = selection(&self.pool);
        let changed = !same(&latest, &self.seen);
        if changed {
            self.seen = latest.clone();
            self.refused = false;
        }
        match &self.mode {
            Mode::Waiting => Ok(true),
            Mode::Remote => Ok(!changed),
            Mode::Merged(_) if !changed && (self.streams.remote.is_some() || !retry) => Ok(true),
            Mode::Local if !changed && (!retry || self.refused || latest.is_none()) => Ok(true),
            Mode::Merged(_) | Mode::Local => {
                let Some(backend) = latest else {
                    // Nothing to merge now: the primary alone sends this view again.
                    if let Some(old) = self.streams.remote.take() {
                        let _ = old.shutdown(Shutdown::Both);
                    }
                    self.epoch += 1;
                    self.mode = Mode::Local;
                    if let Some(sub) = &self.subscription {
                        write_frame(&mut self.streams.local, &sub.frame())?;
                    }
                    return Ok(true);
                };
                match self.connect(&backend)? {
                    Some(remote) => self.merge(backend, remote)?,
                    None if matches!(self.mode, Mode::Merged(_)) && changed => {
                        // The new engine is not reachable yet. Its conversations
                        // wait; the primary's go on.
                        if let Some(old) = self.streams.remote.take() {
                            let _ = old.shutdown(Shutdown::Both);
                        }
                        self.epoch += 1;
                        if let Some(sub) = &self.subscription {
                            self.views.subscribe(false);
                            write_frame(&mut self.streams.local, &sub.frame())?;
                        }
                        self.mode = Mode::Merged(backend);
                    }
                    None => (),
                }
                Ok(true)
            }
        }
    }

    fn hello(&mut self, v: u32, bytes: &[u8]) -> io::Result<()> {
        self.version = Some(v);
        self.streams.public.set_read_timeout(None)?;
        self.seen = selection(&self.pool);
        let backend = self.seen.clone();
        let remote = match &backend {
            Some(backend) => match greet(&self.pool, backend, v) {
                Ok(Some(RemoteGreeting {
                    stream: remote,
                    hello,
                    capabilities,
                    accepts_capabilities,
                })) => {
                    self.remote_accepts_capabilities = accepts_capabilities;
                    self.views.set_engine_capabilities(true, &capabilities);
                    Some((remote, hello))
                }
                Ok(None) => {
                    self.refused = true;
                    None
                }
                Err(e) => {
                    ox_host_service::errlog::record(&format!(
                        "Session routing: the selected release is unavailable: {e}"
                    ));
                    self.schedule_retry();
                    None
                }
            },
            None => None,
        };
        match (wire::negotiate(v).is_some(), remote, backend) {
            (true, Some((remote, _)), Some(backend)) => {
                self.epoch += 1;
                let epoch = self.epoch;
                reader(&remote, self.tx.clone(), Peer::Remote(epoch), move |r| {
                    Event::Reply(Peer::Remote(epoch), r)
                })?;
                self.streams.remote = Some(remote);
                self.mode = Mode::Merged(backend);
                write_raw(&mut self.streams.local, bytes)?;
            }
            (false, Some((remote, hello)), Some(_)) => {
                write_raw(&mut self.streams.public, &hello)?;
                self.epoch += 1;
                let epoch = self.epoch;
                reader(&remote, self.tx.clone(), Peer::Remote(epoch), move |r| {
                    Event::Reply(Peer::Remote(epoch), r)
                })?;
                self.streams.remote = Some(remote);
                let _ = self.streams.local.shutdown(Shutdown::Both);
                self.mode = Mode::Remote;
            }
            _ => {
                self.mode = Mode::Local;
                write_raw(&mut self.streams.local, bytes)?;
            }
        }
        Ok(())
    }

    fn request(&mut self, bytes: ox_desk_core::asks::ZeroizingBytes) -> io::Result<()> {
        if matches!(self.mode, Mode::Remote) {
            return write_raw(self.streams.remote.as_mut().unwrap(), &bytes);
        }
        let Ok(mut request) = serde_json::from_slice::<Client>(&bytes) else {
            // The primary answers a frame it cannot read, as it always has.
            return write_raw(&mut self.streams.local, &bytes);
        };
        match &request {
            Client::Hello { version: v } if self.version.is_none() => {
                return self.hello(*v, &bytes);
            }
            // The public Hello came from the primary. Forward the declaration to
            // a secondary only when its own Hello offered `client_capabilities`.
            Client::Capabilities { capabilities } => {
                self.client_capabilities = Some(Client::Capabilities {
                    capabilities: capabilities.clone(),
                });
                if matches!(self.mode, Mode::Merged(_)) && self.remote_accepts_capabilities {
                    self.send_remote(&request);
                }
                return write_raw(&mut self.streams.local, &bytes);
            }
            Client::Surface { surface: s } => self.surface = Some(*s),
            Client::WatchHandoffReads { proof } => {
                self.handoff_reads = Some(Client::WatchHandoffReads {
                    proof: proof.clone(),
                })
            }
            Client::Subscribe {
                scope, terminal, ..
            } => self.subscription = Some(Subscription::Scope(scope.clone(), *terminal)),
            Client::WatchCatalog => self.subscription = Some(Subscription::Catalog),
            _ => (),
        }
        let backend = match &self.mode {
            Mode::Merged(backend) => Some(backend.clone()),
            _ => None,
        };
        let connected = self.streams.remote.is_some();
        match route(
            &self.pool,
            backend.as_deref(),
            connected,
            &mut self.views,
            &mut request,
        )? {
            Route::Local => write_frame(&mut self.streams.local, &request),
            Route::Remote => {
                if !self.send_remote(&request) {
                    // It went away before its reader noticed.
                    if let Some(reply) = refusal(&request) {
                        write_frame(&mut self.streams.public, &reply)?;
                    }
                }
                Ok(())
            }
            Route::Both => {
                self.send_remote(&request);
                write_frame(&mut self.streams.local, &request)
            }
            Route::Split(frames) => {
                let (local, remote) = *frames;
                self.send_remote(&remote);
                write_frame(&mut self.streams.local, &local)
            }
            Route::Refuse(reply) => write_frame(&mut self.streams.public, &reply),
            Route::Unchanged => write_raw(&mut self.streams.local, &bytes),
        }
    }

    /// Whether the second engine took the frame. A failed write drops that
    /// engine until the connection greets it again; its view is sent again then.
    fn send_remote(&mut self, frame: &Client) -> bool {
        let Some(remote) = self.streams.remote.as_mut() else {
            return false;
        };
        if write_frame(remote, frame).is_ok() {
            return true;
        }
        if let Some(old) = self.streams.remote.take() {
            let _ = old.shutdown(Shutdown::Both);
        }
        self.epoch += 1;
        self.schedule_retry();
        false
    }

    fn reply(&mut self, peer: Peer, bytes: Vec<u8>) -> io::Result<()> {
        let remote = match peer {
            Peer::Remote(n) if n != self.epoch => return Ok(()),
            Peer::Remote(_) => true,
            _ => false,
        };
        match &self.mode {
            Mode::Remote if remote => write_raw(&mut self.streams.public, &bytes),
            Mode::Remote => Ok(()),
            Mode::Merged(backend) => {
                let backend = backend.clone();
                match serde_json::from_slice::<Server>(&bytes) {
                    Ok(frame) => {
                        for public in self.views.incoming(&self.pool, &backend, remote, frame)? {
                            write_frame(&mut self.streams.public, &public)?;
                        }
                        if let Some(side) = self.views.resubscribe.take()
                            && let Some(sub) = &self.subscription
                        {
                            let frame = sub.frame();
                            match (side, self.streams.remote.as_mut()) {
                                (true, Some(remote)) => write_frame(remote, &frame)?,
                                (true, None) => self.views.subscribe(false),
                                (false, _) => write_frame(&mut self.streams.local, &frame)?,
                            }
                        }
                        Ok(())
                    }
                    Err(_) if !remote => write_raw(&mut self.streams.public, &bytes),
                    Err(_) => Ok(()),
                }
            }
            _ if remote => Ok(()),
            _ => {
                // Always parse the initial `Server::Hello` even when the catalog or host
                // inventory exceeds 64 KiB so `hello_seen(Primary)` never stays stuck `false`.
                // Once greeted, only small frames (`Opened`) are parsed and snapshots pass raw.
                if (!self.views.hello_seen(Slot::Primary)
                    || (self.pool.tracking() && bytes.len() <= 64 * 1024))
                    && let Ok(frame) = serde_json::from_slice::<Server>(&bytes)
                {
                    match frame {
                        Server::Hello { capabilities, .. } => {
                            self.views.set_engine_capabilities(false, &capabilities);
                        }
                        Server::Opened { scope, thread, .. } if self.pool.tracking() => {
                            self.pool
                                .owners
                                .bind(&scope, "native", &thread, Slot::Primary)?;
                        }
                        _ => (),
                    }
                }
                write_raw(&mut self.streams.public, &bytes)
            }
        }
    }
}

pub(super) enum Route {
    Local,
    Remote,
    Both,
    /// Each engine resumes from its own cursor: the primary's frame, then the other's.
    Split(Box<(Client, Client)>),
    Refuse(Box<Server>),
    /// To the primary as the client sent it.
    Unchanged,
}

fn unsupported_action_on_slot(views: &Views, slot: Slot, action: &Action) -> Option<&'static str> {
    if !views.hello_seen(slot) {
        return None;
    }
    match action {
        Action::ReadGitDiff(..) if !views.supports_git_diff_scopes(slot) => {
            Some(UNSUPPORTED_GIT_DIFF_SCOPES)
        }
        Action::WatchPr(..) | Action::StopWatchingPr(..) | Action::InvestigatePr(_)
            if !views.supports_pr_watch(slot) =>
        {
            Some(
                "The OX host release that owns this session does not support pull request watching yet.",
            )
        }
        Action::ArmQuotaResume(..) | Action::CancelQuotaResume(_) | Action::CompactThread(_)
            if !views.supports_quota_resume(slot) =>
        {
            Some(
                "The OX host release that owns this session does not support quota auto-resume yet.",
            )
        }
        Action::BuildExecutionPlan(_) if !views.supports_execution_planner(slot) => Some(
            "The OX host release that owns this session does not support the Execution Planner yet.",
        ),
        Action::PreflightPortableTask(_) if !views.supports_portable_task(slot) => {
            Some("The OX host release that owns this session does not support portable tasks yet.")
        }
        Action::ManageMemoryLifecycle(..) if !views.supports_memory_freshness(slot) => Some(
            "The OX host release that owns this session does not support memory freshness yet.",
        ),
        _ => None,
    }
}

fn unsupported_action(
    owners: &super::ownership::Ownership,
    views: &Views,
    slot: Slot,
    request: &Client,
) -> Option<Route> {
    // Review, Fleet and Evidence requests all follow the session owner.
    if let Client::Act { id, action, .. } = request
        && let Some(cap) = action.review_capability()
        && (!views.hello_seen(slot) || !views.supports(slot, cap))
    {
        return Some(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: format!("The owning host has not advertised {cap}."),
        })));
    }
    let needs_hello = matches!(
        request,
        Client::Act {
            action: Action::Checkpoint(..)
                | Action::ReadGitDiff(_, wire::GitDiffScope::Checkpoint { .. }),
            ..
        } | Client::SubmitSecret { .. }
            | Client::DeclineSecret { .. }
    ) || matches!(request, Client::Act { id, .. } if id.starts_with("outbox-"));
    if !views.hello_seen(slot) {
        return if needs_hello {
            refusal(request).map(Route::Refuse)
        } else {
            None
        };
    }
    if let Client::Act {
        id,
        scope,
        action:
            Action::Checkpoint(
                source,
                _,
                wire::CheckpointOperation::Restore {
                    allow_shared: false,
                },
            ),
        ..
    } = request
        && (views.shared_on_peer(slot, scope, source) || owners.peer_active(&scope.project, slot))
    {
        return Some(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: wire::SHARED_CHECKOUT_WARNING.into(),
        })));
    }
    if let Client::Act { id, .. } = request
        && id.starts_with("outbox-")
        && !views.supports(slot, wire::OUTBOX_DEDUPE)
    {
        return Some(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: "Delivery uncertain. The owning host cannot deduplicate this send.".into(),
        })));
    }
    if let Client::Act {
        id,
        action:
            Action::Checkpoint(..) | Action::ReadGitDiff(_, wire::GitDiffScope::Checkpoint { .. }),
        ..
    } = request
        && !views.supports(slot, wire::TURN_CHECKPOINTS)
    {
        return Some(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: "Update the owning host to use turn checkpoints.".into(),
        })));
    }
    if let Client::SubmitSecret { id, .. } | Client::DeclineSecret { id, .. } = request
        && !views.supports(slot, wire::SECRET_REQUEST_CAPABILITY)
    {
        return Some(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: "Update the owning host to answer secret requests.".into(),
        })));
    }
    None
}

pub(super) fn route(
    pool: &Pool,
    backend: Option<&Backend>,
    connected: bool,
    views: &mut Views,
    request: &mut Client,
) -> io::Result<Route> {
    let Some(backend) = backend else {
        // No second engine on this connection. Never send a request that belongs to
        // the other release to the primary: a job number or approval would resolve
        // to a different worker there.
        return Ok(match owner(pool, Slot::Primary, request)? {
            Some(Slot::Secondary) => refusal(request).map_or(Route::Unchanged, Route::Refuse),
            _ => {
                if let Some(r) = unsupported_action(&pool.owners, views, Slot::Primary, request) {
                    return Ok(r);
                }
                if let Client::Act { id, action, .. } = &*request
                    && let Some(msg) = unsupported_action_on_slot(views, Slot::Primary, action)
                {
                    return Ok(Route::Refuse(Box::new(Server::Error {
                        id: Some(id.clone()),
                        message: msg.into(),
                    })));
                }
                if let Client::RunProjectAction { id, .. } | Client::ApproveRepoHook { id, .. } =
                    &*request
                    && views.hello_seen(Slot::Primary)
                    && !views.supports_project_actions(Slot::Primary)
                {
                    return Ok(Route::Refuse(Box::new(Server::Error {
                        id: Some(id.clone()),
                        message: "This OX host release does not support repository actions or worktree hooks yet.".into(),
                    })));
                }
                if let Client::SearchTranscripts { id, .. } = &*request
                    && views.hello_seen(Slot::Primary)
                    && !views.supports_transcript_search(Slot::Primary)
                {
                    return Ok(Route::Refuse(Box::new(Server::Error {
                        id: Some(id.clone()),
                        message:
                            "This OX host release does not support full-text transcript search yet."
                                .into(),
                    })));
                }
                Route::Unchanged
            }
        });
    };
    let either = if connected { Route::Both } else { Route::Local };
    match request {
        // Either engine may ask this client to relay a handoff history read, and
        // the page goes back to the engine that asked.
        Client::Surface { .. } | Client::WatchHandoffReads { .. } => return Ok(either),
        Client::FinishHandoffRead { token, .. } => {
            return Ok(match views.relay_side(token) {
                Slot::Secondary if connected => Route::Remote,
                _ => Route::Local,
            });
        }
        Client::ListProcesses { id } => {
            if connected {
                views.request_processes(id);
            }
            return Ok(either);
        }
        Client::FleetSummary { id } => {
            if connected {
                views.request_fleet(id);
            }
            return Ok(either);
        }
        Client::WatchCatalog => {
            views.subscribe(connected);
            return Ok(either);
        }
        Client::Subscribe { scope, after, .. } if scope.as_ref().is_some_and(primary_only) => {
            views.subscribe(false);
            *after = None;
            return Ok(Route::Local);
        }
        Client::Subscribe {
            scope,
            after,
            terminal,
        } => {
            if connected
                && scope.is_some()
                && let Some(cursor) = after.clone()
                && let Some([local, remote]) = views.resume(pool, backend, &cursor)
            {
                let frame = |after| Client::Subscribe {
                    scope: scope.clone(),
                    after,
                    terminal: *terminal,
                };
                return Ok(Route::Split(Box::new((frame(local), frame(remote)))));
            }
            views.subscribe(connected);
            *after = None;
            return Ok(either);
        }
        _ => (),
    }
    // While the second engine is unreachable, a new conversation starts here.
    let mut new = if connected {
        backend.admission
    } else {
        Slot::Primary
    };
    // The palette, search results, notices and limits show in the scope detail
    // the client holds, so a request for them goes to the engine that sent it.
    if connected
        && let Client::Act { scope, action, .. } = &*request
        && matches!(ownership::target(action), Target::Scope)
        && let Some(side) = views.detail_side(scope)
    {
        new = side;
    }
    if let Some(reply) = refused(pool, request)? {
        return Ok(Route::Refuse(reply));
    }
    if let Client::RunProjectAction { id, .. } | Client::ApproveRepoHook { id, .. } = &*request {
        if !views.hello_seen(Slot::Primary) || views.supports_project_actions(Slot::Primary) {
            return Ok(Route::Local);
        }
        if connected && views.supports_project_actions(Slot::Secondary) {
            return Ok(Route::Remote);
        }
        return Ok(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message:
                "This OX host release does not support repository actions or worktree hooks yet."
                    .into(),
        })));
    }
    if let Client::SearchTranscripts { id, .. } = &*request {
        if !views.hello_seen(Slot::Primary) || views.supports_transcript_search(Slot::Primary) {
            return Ok(Route::Local);
        }
        if connected && views.supports_transcript_search(Slot::Secondary) {
            return Ok(Route::Remote);
        }
        return Ok(Route::Refuse(Box::new(Server::Error {
            id: Some(id.clone()),
            message: "This OX host release does not support full-text transcript search yet."
                .into(),
        })));
    }
    let slot = owner(pool, new, request)?.unwrap_or(Slot::Primary);
    let reachable = slot == Slot::Primary || connected;
    if reachable {
        if let Some(r) = unsupported_action(&pool.owners, views, slot, request) {
            return Ok(r);
        }
        if let Client::Act { id, action, .. } = &*request
            && let Some(msg) = unsupported_action_on_slot(views, slot, action)
        {
            return Ok(Route::Refuse(Box::new(Server::Error {
                id: Some(id.clone()),
                message: msg.into(),
            })));
        }
    }
    Ok(match slot {
        Slot::Primary => Route::Local,
        Slot::Secondary if connected => Route::Remote,
        Slot::Secondary => refusal(request).map_or(Route::Local, Route::Refuse),
    })
}

/// The engine that owns a request's work. `None` for requests the primary
/// answers for the whole host, and for every request without a second engine.
fn owner(pool: &Pool, new: Slot, request: &mut Client) -> io::Result<Option<Slot>> {
    if !pool.tracking() {
        return Ok(None);
    }
    let canonical =
        |scope: &Scope| crate::runtime::canonical_scope_with_ancestor_fallback(scope.clone());
    Ok(Some(match request {
        Client::Act {
            scope,
            action,
            id,
            approval,
        } => destination(
            pool,
            new,
            &canonical(scope)?,
            action,
            id,
            approval.as_deref(),
        )?,
        Client::SubmitSecret {
            scope,
            request,
            approval,
            ..
        }
        | Client::DeclineSecret {
            scope,
            request,
            approval,
            ..
        } => {
            let scope = canonical(scope)?;
            if primary_only(&scope) {
                Slot::Primary
            } else {
                match pool.owners.owner(&scope, "approval", approval)? {
                    Some(Slot::Secondary) => match views::native_id(request) {
                        Some(native) => {
                            *request = native;
                            Slot::Secondary
                        }
                        None => Slot::Primary,
                    },
                    _ => Slot::Primary,
                }
            }
        }
        Client::ReadLiveActivity { scope, thread }
        | Client::TerminalPreview { scope, thread, .. } => pool
            .owners
            .owner(&canonical(scope)?, "native", thread)?
            .unwrap_or(Slot::Primary),
        Client::MessageSession { thread, .. } => {
            message_owner(pool, thread)?.unwrap_or(Slot::Primary)
        }
        // A gateway's workers stay in one ledger, so its job numbers stay unambiguous.
        // Its first worker starts where new conversations start.
        // An OpenCode worker starts on the primary, like every OpenCode route.
        Client::WorkerLaunch { caller, start, .. } => pool.owners.bind_gateway(
            caller,
            if local_opencode(start) {
                Slot::Primary
            } else {
                new
            },
        )?,
        Client::WorkerCall { caller, call, .. } => caller_owner(pool, caller, call)?,
        // A handoff is exported by the engine that runs its source conversation,
        // and read from the export that engine wrote.
        Client::PrepareRemoteHandoff { scope, start, .. } => pool
            .owners
            .owner(&canonical(scope)?, "native", &start.source)?
            .unwrap_or(Slot::Primary),
        Client::ReadHandoffPage { transfer, .. } => match uuid::Uuid::parse_str(transfer) {
            Ok(id)
                if pool
                    .state
                    .join(absorb::SECONDARY)
                    .join("handoff-exports")
                    .join(format!("{id}.json"))
                    .exists() =>
            {
                Slot::Secondary
            }
            _ => Slot::Primary,
        },
        // A received handoff starts a conversation where new ones start, except
        // in an OpenCode project, which stays with the primary; the sender then
        // asks that engine how it went.
        Client::ReceiveRemoteHandoff { id, scope, .. } => {
            let scope = canonical(scope)?;
            let slot = if primary_only(&scope) {
                Slot::Primary
            } else {
                new
            };
            pool.owners.bind(&scope, "handoff", id, slot)?
        }
        Client::InspectHandoffTarget { id, scope } => pool
            .owners
            .owner(&canonical(scope)?, "handoff", id)?
            .unwrap_or(Slot::Primary),
        _ => return Ok(None),
    }))
}

/// The answer to a request whose engine is unreachable. `None` when the request
/// has no reply of its own; the primary answers it then.
fn refusal(request: &Client) -> Option<Box<Server>> {
    let id = match request {
        Client::Act { id, .. }
        | Client::SubmitSecret { id, .. }
        | Client::DeclineSecret { id, .. }
        | Client::RunProjectAction { id, .. }
        | Client::ApproveRepoHook { id, .. }
        | Client::SearchTranscripts { id, .. } => {
            return Some(Box::new(Server::Error {
                id: Some(id.clone()),
                message: RECONNECTING.into(),
            }));
        }
        Client::MessageSession { id, .. }
        | Client::WorkerLaunch { id, .. }
        | Client::WorkerCall { id, .. }
        | Client::PrepareRemoteHandoff { id, .. }
        | Client::ReadHandoffPage { id, .. }
        | Client::ReceiveRemoteHandoff { id, .. }
        | Client::InspectHandoffTarget { id, .. } => id,
        _ => return None,
    };
    Some(Box::new(Server::WorkerReply {
        id: id.clone(),
        result: None,
        error: Some(RECONNECTING.into()),
    }))
}

/// The engine that runs the conversation a message names by its ID or a unique
/// prefix of it. Each engine matches prefixes among its own conversations, so a
/// prefix that recorded conversations on both engines share goes to neither.
/// `None` when the prefix is ambiguous.
fn message_owner(pool: &Pool, thread: &str) -> io::Result<Option<Slot>> {
    if let Some(owner) = pool.owners.thread_owner(thread)? {
        return Ok(Some(owner));
    }
    let found = pool.owners.prefix_owners(thread)?;
    if found.iter().any(|(_, slot)| *slot == Slot::Secondary)
        && found.iter().any(|(_, slot)| *slot == Slot::Primary)
    {
        return Ok(None);
    }
    Ok(Some(found.first().map_or(Slot::Primary, |(_, slot)| *slot)))
}

/// An OpenCode worker that would start on this host.
fn local_opencode(start: &ox_desk_core::origin::WorkerStart) -> bool {
    start.host.is_none() && start.runtime == ox_desk_core::runtime::Runtime::OpenCode
}

/// The conversation that would start an OpenCode worker or handoff on this
/// host, from a button or a typed `/worker` or `/handoff` command.
fn opencode_from(action: &Action) -> Option<&str> {
    use ox_desk_core::{handoff::HandoffStart, origin::WorkerStart};
    let local_handoff = |h: &HandoffStart| {
        h.host.is_none() && h.runtime == ox_desk_core::runtime::Runtime::OpenCode
    };
    match action {
        Action::StartWorker(start) => local_opencode(start).then_some(start.parent.as_str()),
        Action::StartHandoff(start) => local_handoff(start).then_some(start.source.as_str()),
        Action::SendText(Some(thread), text) | Action::SendImages(Some(thread), text, _) => {
            let worker = matches!(WorkerStart::parse_command(thread, text), Some(Ok(s)) if local_opencode(&s));
            let handoff = matches!(HandoffStart::parse_command(thread, text), Some(Ok(h)) if local_handoff(&h));
            (worker || handoff).then_some(thread.as_str())
        }
        _ => None,
    }
}

/// A request no engine can take while both run: an OpenCode worker for a
/// parent on the second engine (OpenCode stays with the primary, see
/// `primary_only`), or a message whose thread prefix matches conversations on
/// both engines.
fn refused(pool: &Pool, request: &Client) -> io::Result<Option<Box<Server>>> {
    if !pool.tracking() {
        return Ok(None);
    }
    let (id, message) = match request {
        Client::WorkerLaunch { id, caller, start }
            if local_opencode(start)
                && pool.owners.gateway_owner(caller)? == Some(Slot::Secondary) =>
        {
            (id, super::OPENCODE_DURING_UPDATE.to_owned())
        }
        Client::Act {
            id, scope, action, ..
        } => {
            let Some(parent) = opencode_from(action) else {
                return Ok(None);
            };
            let scope = crate::runtime::canonical_scope_with_ancestor_fallback(scope.clone())?;
            if pool.owners.owner(&scope, "native", parent)? != Some(Slot::Secondary) {
                return Ok(None);
            }
            return Ok(Some(Box::new(Server::Error {
                id: Some(id.clone()),
                message: super::OPENCODE_DURING_UPDATE.into(),
            })));
        }
        Client::MessageSession { id, thread, .. } if message_owner(pool, thread)?.is_none() => (
            id,
            format!("{thread:?} is ambiguous. Use a longer thread ID."),
        ),
        _ => return Ok(None),
    };
    Ok(Some(Box::new(Server::WorkerReply {
        id: id.clone(),
        result: None,
        error: Some(message),
    })))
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
const UNSUPPORTED_GIT_DIFF_SCOPES: &str =
    "The OX host release that owns this session does not support Git diff scopes yet.";

fn must_pin(action: &Action) -> bool {
    matches!(
        action,
        Action::SendText(..)
            | Action::QueuePrompt(..)
            | Action::PromoteQueuedPrompt(..)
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

/// The engine that holds a session move: its own move ledger lists it.
fn move_owner(pool: &Pool, operation: &str) -> Slot {
    let listed = std::fs::read(
        pool.state
            .join(absorb::SECONDARY)
            .join("session-moves-v1.json"),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    .is_some_and(|ledger| ledger["moves"].get(operation).is_some());
    if listed {
        Slot::Secondary
    } else {
        Slot::Primary
    }
}

fn destination(
    pool: &Pool,
    new: Slot,
    scope: &Scope,
    action: &mut Action,
    id: &str,
    approval: Option<&str>,
) -> io::Result<Slot> {
    if primary_only(scope) {
        return Ok(Slot::Primary);
    }
    let target = ownership::target(action);
    // Only where new work starts can change between a request and its retry; a
    // conversation's or an approval's owner is already recorded.
    let pin = must_pin(action) && matches!(target, Target::Draft | Target::Scope);
    // A retry of new work the primary already journaled stays there.
    if pin && crate::action_journal::Journal::exists(&pool.state, scope, id)? {
        return pool.owners.bind(scope, "request", id, Slot::Primary);
    }
    let preferred = match target {
        Target::Draft => new,
        // The engine whose scope detail the client holds; see `route`.
        Target::Scope => new,
        Target::Move(operation) => move_owner(pool, operation),
        Target::Host => Slot::Primary,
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
    if pin {
        pool.owners.bind(scope, "request", id, preferred)
    } else {
        Ok(preferred)
    }
}

#[cfg(test)]
mod large_hello_tests {
    use super::*;
    use ox_desk_core::{
        asks::SecretString,
        runtime::{RequestId, Route as RuntimeRoute},
    };
    use std::path::PathBuf;

    #[test]
    fn primary_hello_over_64kib_still_records_capabilities_and_admits_secret_submissions() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("host.sock");
        let pool = Arc::new(Pool {
            state: dir.path().to_path_buf(),
            socket_dir: dir.path().to_path_buf(),
            local: dir.path().join("gen-a"),
            selected: std::sync::Mutex::new(None),
            transition: std::sync::Mutex::new(()),
            listeners: std::sync::Mutex::new(Vec::new()),
            owners: ownership::Ownership::open(dir.path()).unwrap(),
            bridges: std::sync::atomic::AtomicUsize::new(0),
            public: socket_path,
            ranges: std::sync::Mutex::new(std::collections::HashMap::new()),
            switching: std::sync::atomic::AtomicBool::new(false),
            draining: std::sync::Mutex::new(None),
            resumable: std::sync::Mutex::new(std::collections::VecDeque::new()),
        });
        let (mut client_pub, bridge_pub) = UnixStream::pair().unwrap();
        let (mut engine_local, bridge_local) = UnixStream::pair().unwrap();
        client_pub
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        engine_local
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();

        let bridge_pool = Arc::clone(&pool);
        let handle = thread::spawn(move || {
            serve(
                bridge_pool,
                Streams {
                    public: bridge_pub,
                    local: bridge_local,
                    remote: None,
                },
            )
        });

        // 1. Client sends Hello; Primary replies with an >80 KiB `Server::Hello` advertising `secret_request`.
        write_frame(
            &mut client_pub,
            &Client::Hello {
                version: wire::VERSION,
            },
        )
        .unwrap();
        let mut local_reader = BufReader::new(engine_local.try_clone().unwrap());
        let first_req: Client =
            serde_json::from_slice(&read_line(&mut local_reader).unwrap()).unwrap();
        assert!(matches!(first_req, Client::Hello { .. }));

        let big_projects: Vec<PathBuf> = (0..1800)
            .map(|idx| {
                PathBuf::from(format!(
                    "/srv/large-fleet-inventory/workspace-project-{idx:04}"
                ))
            })
            .collect();
        let large_hello = Server::Hello {
            version: wire::VERSION,
            host: None,
            projects: big_projects,
            routes: vec![RuntimeRoute::CODEX_SUBSCRIPTION],
            capabilities: vec![
                wire::CLIENT_CAPABILITIES.into(),
                wire::SECRET_REQUEST_CAPABILITY.into(),
            ],
        };
        let hello_bytes = serde_json::to_vec(&large_hello).unwrap();
        assert!(
            hello_bytes.len() > 64 * 1024,
            "expected >64 KiB Server::Hello, got {} B",
            hello_bytes.len()
        );
        write_frame(&mut engine_local, &large_hello).unwrap();

        let mut pub_reader = BufReader::new(client_pub.try_clone().unwrap());
        let forwarded_hello: Server =
            serde_json::from_slice(&read_line(&mut pub_reader).unwrap()).unwrap();
        assert!(matches!(forwarded_hello, Server::Hello { .. }));

        // 2. Client immediately sends `Client::SubmitSecret`: because the >64 KiB `Server::Hello`
        // was parsed, `hello_seen(Primary)` is `true` and `secret_request` is recognized!
        let scope = Scope {
            project: dir.path().to_path_buf(),
            route: RuntimeRoute::CODEX_SUBSCRIPTION,
        };
        write_frame(
            &mut client_pub,
            &Client::SubmitSecret {
                id: "sec-req-1".into(),
                scope,
                request: RequestId::Text("ox-secret-1".into()),
                approval: "tok-1".into(),
                secret: SecretString::new("sk_bridge_zeroized_test"),
            },
        )
        .unwrap();
        let forwarded_submit: Client =
            serde_json::from_slice(&read_line(&mut local_reader).unwrap()).unwrap();
        assert!(matches!(forwarded_submit, Client::SubmitSecret { id, .. } if id == "sec-req-1"));

        drop(pub_reader);
        drop(local_reader);
        drop(client_pub);
        drop(engine_local);
        let _ = handle.join();
    }
}
