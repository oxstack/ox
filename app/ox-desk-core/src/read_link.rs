//! One long-lived session socket per paired host for one-shot reads.
//!
//! Each read used to open its own socket: a signed proof, a `Hello` (about
//! 100 KB on a real host) and then the request, three round trips or more for
//! a few hundred bytes of answer. Here a host's first read opens one socket,
//! and later reads reuse it: each sends its request with a fresh id and waits
//! for the replies that echo that id. One reader thread hands each reply to
//! the request it answers, so reads can run at the same time.
//!
//! Only requests whose replies carry their id travel here. A reply-less frame
//! that names no request (an `Error` without an id) could belong to any of
//! them, so it ends the socket and fails every waiting read; the next read
//! opens a new one. A subscription, a catalog watch or anything streamed keeps
//! a socket of its own.
use crate::host_protocol::{Client, Server, read_frame};
use std::{
    collections::HashMap,
    io::{self, BufRead as _, BufReader, Write as _},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

/// How long a read waits for each frame of its answer. A read that hears
/// nothing for this long ends the socket, since the host or the path to it has
/// stopped answering.
pub const ANSWER: Duration = Duration::from_secs(30);
/// A socket is replaced after this long, so the host's name, projects and
/// routes from its `Hello` are never older than this.
pub const MAX_AGE: Duration = Duration::from_secs(10 * 60);
/// A socket that has carried nothing for this long closes. The hosts screen
/// polls every 30 seconds, so the links it uses stay open while it shows.
pub const IDLE: Duration = Duration::from_secs(2 * 60);

/// The id a host frame answers, when it answers one request.
fn answers(frame: &Server) -> Option<&str> {
    match frame {
        Server::Discovered { id, .. }
        | Server::DiscoveredEnd { id, .. }
        | Server::Scratch { id, .. }
        | Server::Worktree { id, .. }
        | Server::Worktrees { id, .. }
        | Server::WorktreeRemoved { id, .. }
        | Server::WorktreeHookApprovalRequired { id, .. }
        | Server::ProjectActionResult { id, .. }
        | Server::RepoHooksApproved { id, .. }
        | Server::TranscriptSearch { id, .. }
        | Server::Projects { id, .. }
        | Server::Routines { id, .. }
        | Server::WorkspaceFile { id, .. }
        | Server::ReviewResult { id, .. }
        | Server::GitDiff { id, .. }
        | Server::ExecutionPlan { id, .. }
        | Server::PortableTaskPreflight { id, .. }
        | Server::MemoryLifecycle { id, .. }
        | Server::Processes { id, .. }
        | Server::WorkerReply { id, .. }
        | Server::FleetSummary { id, .. } => Some(id),
        Server::Error { id: Some(id), .. } => Some(id),
        _ => None,
    }
}

/// The requests waiting for an answer, by id. `None` once the socket ended.
type Waiting = Arc<Mutex<Option<HashMap<String, Sender<Server>>>>>;

/// How long a link waits and lives.
#[derive(Clone, Copy)]
pub struct Timing {
    pub answer: Duration,
    pub max_age: Duration,
    pub idle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            answer: ANSWER,
            max_age: MAX_AGE,
            idle: IDLE,
        }
    }
}

/// One open socket and what its host said in its `Hello`.
pub struct ReadLink<H> {
    pub hello: H,
    writer: Mutex<UnixStream>,
    waiting: Waiting,
    /// The bridge forwards one `Discover` at a time per socket and closes a
    /// socket that sends a second, so discoveries on one link take turns.
    discover: Mutex<()>,
    opened: Instant,
    timing: Timing,
}

impl<H> ReadLink<H> {
    /// Take over a socket whose `Hello` exchange is done.
    pub fn start(socket: UnixStream, input: BufReader<UnixStream>, hello: H) -> io::Result<Self> {
        Self::start_with(socket, input, hello, Timing::default())
    }

    pub fn start_with(
        socket: UnixStream,
        mut input: BufReader<UnixStream>,
        hello: H,
        timing: Timing,
    ) -> io::Result<Self> {
        // The reader stops when the socket carries nothing for `idle` while no
        // read is waiting. A waiting read has its own, shorter wait for each
        // frame, so the idle time never cuts one short.
        socket.set_read_timeout(Some(timing.idle))?;
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let reader = Arc::clone(&waiting);
        let close = socket.try_clone()?;
        thread::Builder::new()
            .name("ox-read-link".into())
            .spawn(move || {
                loop {
                    // Wait for the next frame to start, so an idle timeout
                    // never drops part of one.
                    match input.fill_buf() {
                        Ok([]) => break,
                        Ok(_) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            // Decided under the lock a new read registers
                            // under: it either keeps the socket open or finds
                            // it closed before its request is sent.
                            let mut waiting = reader.lock().unwrap();
                            if waiting.as_ref().is_some_and(|waiting| !waiting.is_empty()) {
                                continue;
                            }
                            waiting.take();
                            break;
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                    let Ok(frame) = read_frame(&mut input) else {
                        break;
                    };
                    let Some(id) = answers(&frame).map(str::to_owned) else {
                        if matches!(frame, Server::Error { .. }) {
                            break;
                        }
                        continue;
                    };
                    let waiting = reader.lock().unwrap();
                    if let Some(sender) = waiting.as_ref().and_then(|waiting| waiting.get(&id)) {
                        let _ = sender.send(frame);
                    }
                }
                // Dropping every sender wakes every waiting read.
                reader.lock().unwrap().take();
                let _ = close.shutdown(Shutdown::Both);
            })
            .map_err(io::Error::other)?;
        Ok(Self {
            hello,
            writer: Mutex::new(socket),
            waiting,
            discover: Mutex::new(()),
            opened: Instant::now(),
            timing,
        })
    }

    /// Whether the socket is still open.
    fn open(&self) -> bool {
        self.waiting.lock().unwrap().is_some()
    }

    /// Whether later reads may still use this socket.
    pub fn usable(&self) -> bool {
        self.opened.elapsed() < self.timing.max_age && self.open()
    }

    /// End the socket. Waiting reads fail at once.
    pub fn close(&self) {
        self.waiting.lock().unwrap().take();
        let _ = self.writer.lock().unwrap().shutdown(Shutdown::Both);
    }

    /// Send `frame`, whose id is `id`, and hand each frame answering that id to
    /// `answer` until it returns a result. A `Discover` waits for the one
    /// before it on this socket.
    ///
    /// A request that never left fails with `NotConnected`; any read may be
    /// sent again on a new socket. A socket lost after the request was sent
    /// fails it with `ConnectionAborted`: only a read that may run twice is
    /// sent again.
    pub fn request<T>(
        &self,
        frame: &Client,
        id: &str,
        answer: impl FnMut(Server) -> Option<io::Result<T>>,
    ) -> io::Result<T> {
        self.request_with_timeout(frame, id, self.timing.answer, answer)
    }

    /// Like [`Self::request`], overriding the per-frame wait timeout for one
    /// slower request (such as `Worktrees` or full `Discover`).
    pub fn request_with_timeout<T>(
        &self,
        frame: &Client,
        id: &str,
        timeout: Duration,
        mut answer: impl FnMut(Server) -> Option<io::Result<T>>,
    ) -> io::Result<T> {
        let _turn = matches!(frame, Client::Discover { .. })
            .then(|| self.discover.lock().unwrap_or_else(|e| e.into_inner()));
        let replies = self.register(id)?;
        let result = self.exchange(
            frame,
            |wait| replies.recv_timeout(wait),
            timeout,
            &mut answer,
        );
        if let Some(waiting) = self.waiting.lock().unwrap().as_mut() {
            waiting.remove(id);
        }
        result
    }

    fn register(&self, id: &str) -> io::Result<Receiver<Server>> {
        let (sender, replies) = mpsc::channel();
        let mut waiting = self.waiting.lock().unwrap();
        let waiting = waiting.as_mut().ok_or_else(unsent)?;
        if waiting.insert(id.to_owned(), sender).is_some() {
            return Err(io::Error::other("A read with this id is already waiting."));
        }
        Ok(replies)
    }

    fn exchange<T>(
        &self,
        frame: &Client,
        mut receive: impl FnMut(Duration) -> Result<Server, RecvTimeoutError>,
        timeout: Duration,
        answer: &mut impl FnMut(Server) -> Option<io::Result<T>>,
    ) -> io::Result<T> {
        let mut line = serde_json::to_vec(frame).map_err(io::Error::other)?;
        line.push(b'\n');
        if self.writer.lock().unwrap().write_all(&line).is_err() {
            self.close();
            return Err(unsent());
        }
        loop {
            // Each frame of the answer restarts the wait, so a long answer in
            // many frames is not cut off while it keeps coming.
            match receive(timeout) {
                Ok(frame) => {
                    if let Some(result) = answer(frame) {
                        return result;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.close();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The host did not answer.",
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(lost()),
            }
        }
    }
}

impl<H> Drop for ReadLink<H> {
    /// The last read of a link replaced for its age closes it.
    fn drop(&mut self) {
        self.close();
    }
}

fn lost() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "The connection to the host was lost.",
    )
}

fn unsent() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "The connection to the host was lost before the request was sent.",
    )
}

/// The read links of every paired host, by the credential's local id.
pub struct Pool<H> {
    slots: Mutex<Option<HashMap<String, Arc<Slot<H>>>>>,
}

struct Slot<H> {
    state: Mutex<SlotState<H>>,
    /// Woken when an open finishes.
    opened: Condvar,
    /// Set when the slot was closed while a link was being opened for it or
    /// used: the link is then closed after the read that holds it.
    closed: AtomicBool,
}

struct SlotState<H> {
    link: Option<Arc<ReadLink<H>>>,
    /// A read is opening a link; the others wait for its result.
    opening: bool,
    /// Counts finished opens, so a waiting read knows the failure is its own.
    opens: u64,
    /// How the last open failed, for the reads that waited on it.
    failed: Option<(io::ErrorKind, String)>,
}

/// A link taken from the pool for one read.
struct Held<H> {
    link: Arc<ReadLink<H>>,
    /// Opened for this read or the reads that waited on it, not reused.
    fresh: bool,
    slot: Arc<Slot<H>>,
}

impl<H> Held<H> {
    /// After the read: a link whose host was closed meanwhile closes now.
    fn release(self) {
        if self.slot.closed.load(Ordering::Relaxed) {
            self.link.close();
        }
    }
}

impl<H> Default for Pool<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> Pool<H> {
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new(None),
        }
    }

    /// Run `read` on `key`'s link, opening one with `open` when there is none
    /// or it ended. A read whose request never left runs again on a new link.
    /// A reused link lost after the request left is replaced too and, when
    /// `retry`, the read runs once more on the new link: only idempotent reads
    /// that may run twice ask for that (never side-effectful mutations such as
    /// `Client::RunProjectAction`, which must pass `retry = false`).
    pub fn with<T>(
        &self,
        key: &str,
        retry: bool,
        open: impl Fn() -> io::Result<ReadLink<H>>,
        read: impl Fn(&ReadLink<H>) -> io::Result<T>,
    ) -> io::Result<T> {
        let held = self.link(key, &open)?;
        let result = read(&held.link);
        // After the host's links were closed, as when the app went to the
        // background, a read does not open a new one.
        let closed = held.slot.closed.load(Ordering::Relaxed);
        let again = match &result {
            Err(error) if !held.fresh && !closed => {
                error.kind() == io::ErrorKind::NotConnected
                    || (retry && error.kind() == io::ErrorKind::ConnectionAborted)
            }
            _ => false,
        };
        held.release();
        if !again {
            return result;
        }
        let held = self.link(key, &open)?;
        let result = read(&held.link);
        held.release();
        result
    }

    fn slot(&self, key: &str) -> Arc<Slot<H>> {
        Arc::clone(
            self.slots
                .lock()
                .unwrap()
                .get_or_insert_default()
                .entry(key.to_owned())
                .or_insert_with(|| {
                    Arc::new(Slot {
                        state: Mutex::new(SlotState {
                            link: None,
                            opening: false,
                            opens: 0,
                            failed: None,
                        }),
                        opened: Condvar::new(),
                        closed: AtomicBool::new(false),
                    })
                }),
        )
    }

    fn link(&self, key: &str, open: &impl Fn() -> io::Result<ReadLink<H>>) -> io::Result<Held<H>> {
        let slot = self.slot(key);
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        // One open per host at a time: reads that arrive meanwhile wait for
        // it and share its link, or its failure.
        let mut waited = None;
        loop {
            if let Some(link) = state.link.as_ref().filter(|link| link.usable()) {
                return Ok(Held {
                    link: Arc::clone(link),
                    fresh: waited.is_some(),
                    slot: Arc::clone(&slot),
                });
            }
            if let Some(opens) = waited
                && state.opens == opens + 1
                && let Some((kind, message)) = &state.failed
            {
                return Err(io::Error::new(*kind, message.clone()));
            }
            if !state.opening {
                break;
            }
            waited = Some(state.opens);
            state = slot
                .opened
                .wait_while(state, |state| state.opening)
                .unwrap_or_else(|e| e.into_inner());
        }
        // A link replaced for its age stays open for the reads still using
        // it; the last of them closes it. A link that ended is already closed.
        state.link = None;
        state.opening = true;
        drop(state);
        // An opener that panics still ends its open, so the reads waiting on
        // it, and later reads of this host, are not left waiting for good.
        let opening = Opening { slot: &slot };
        let opened = open().map(Arc::new);
        std::mem::forget(opening);
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        state.opening = false;
        state.opens += 1;
        let result = match opened {
            Ok(link) => {
                state.failed = None;
                if !slot.closed.load(Ordering::Acquire) {
                    state.link = Some(Arc::clone(&link));
                }
                Ok(Held {
                    link,
                    fresh: true,
                    slot: Arc::clone(&slot),
                })
            }
            Err(error) => {
                state.failed = Some((error.kind(), error.to_string()));
                Err(error)
            }
        };
        drop(state);
        slot.opened.notify_all();
        result
    }

    /// Close the links of every host but `keep`. Never waits for a link being
    /// opened: that one is closed by its opener after its read.
    pub fn close_except(&self, keep: Option<&str>) {
        let closing: Vec<_> = {
            let mut slots = self.slots.lock().unwrap();
            let slots = slots.get_or_insert_default();
            let keys: Vec<String> = slots
                .keys()
                .filter(|key| Some(key.as_str()) != keep)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| slots.remove(&key))
                .collect()
        };
        for slot in closing {
            close_slot(&slot);
        }
    }

    /// Drop `key`'s cached link when `should_retire` matches its handshake,
    /// without closing the socket: active borrowers finish their reads and the
    /// last `Arc<ReadLink<H>>` drop closes it.
    pub fn retire_if(&self, key: &str, should_retire: impl FnOnce(&H) -> bool) {
        let slot = self
            .slots
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|slots| slots.get(key))
            .cloned();
        if let Some(slot) = slot {
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            if state
                .link
                .as_ref()
                .is_some_and(|link| should_retire(&link.hello))
            {
                state.link = None;
            }
        }
    }

    /// Close `key`'s link, as when its pairing is removed.
    pub fn close(&self, key: &str) {
        let slot = self
            .slots
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|slots| slots.remove(key));
        if let Some(slot) = slot {
            close_slot(&slot);
        }
    }
}

/// An open in progress. Dropped only when the opener unwinds.
struct Opening<'a, H> {
    slot: &'a Slot<H>,
}

impl<H> Drop for Opening<'_, H> {
    fn drop(&mut self) {
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        state.opening = false;
        state.opens += 1;
        state.failed = Some((
            io::ErrorKind::Other,
            "Opening the connection to the host failed.".into(),
        ));
        drop(state);
        self.slot.opened.notify_all();
    }
}

fn close_slot<H>(slot: &Slot<H>) {
    slot.closed.store(true, Ordering::Release);
    // `slot.state` is never held across I/O (only brief state transitions), so
    // acquiring the lock avoids leaking a pooled link/thread if another caller
    // momentarily inspects `usable()`.
    let link = slot
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .link
        .take();
    if let Some(link) = link {
        link.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A host on the other end of a socket pair. It answers `ListProcesses`
    /// with its id after `delay`, unless the id is "silent" (never) or
    /// "orphan" (an error naming no request).
    fn host(delay: Duration) -> (UnixStream, BufReader<UnixStream>) {
        use std::io::BufRead as _;
        fn send(output: &mut UnixStream, frame: &Server) {
            let mut line = serde_json::to_vec(frame).unwrap();
            line.push(b'\n');
            let _ = output.write_all(&line);
        }
        let (client, host) = UnixStream::pair().unwrap();
        thread::spawn(move || {
            let input = BufReader::new(host.try_clone().unwrap());
            for line in input.lines() {
                let Ok(line) = line else { break };
                let Ok(Client::ListProcesses { id }) = serde_json::from_str(&line) else {
                    continue;
                };
                let mut output = host.try_clone().unwrap();
                match id.as_str() {
                    "silent" => {}
                    "orphan" => send(
                        &mut output,
                        &Server::Error {
                            id: None,
                            message: "?".into(),
                        },
                    ),
                    _ => {
                        thread::spawn(move || {
                            thread::sleep(delay);
                            send(
                                &mut output,
                                &Server::Processes {
                                    id,
                                    processes: Vec::new(),
                                },
                            );
                        });
                    }
                }
            }
        });
        let input = BufReader::new(client.try_clone().unwrap());
        (client, input)
    }

    fn quick() -> Timing {
        Timing {
            answer: Duration::from_millis(400),
            max_age: MAX_AGE,
            idle: Duration::from_secs(5),
        }
    }

    fn list<H>(link: &ReadLink<H>, id: &str) -> io::Result<String> {
        link.request(
            &Client::ListProcesses { id: id.into() },
            id,
            |frame| match frame {
                Server::Processes { id, .. } => Some(Ok(id)),
                Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                _ => None,
            },
        )
    }

    #[test]
    fn concurrent_reads_on_one_socket_each_get_their_own_answer() {
        let (socket, input) = host(Duration::from_millis(50));
        let link = ReadLink::start(socket, input, "hello").unwrap();
        assert_eq!(link.hello, "hello");
        thread::scope(|scope| {
            let reads: Vec<_> = (0..8)
                .map(|n| {
                    let link = &link;
                    scope.spawn(move || list(link, &format!("read-{n}")).unwrap())
                })
                .collect();
            for (n, read) in reads.into_iter().enumerate() {
                assert_eq!(read.join().unwrap(), format!("read-{n}"));
            }
        });
        assert!(link.usable());
    }

    #[test]
    fn an_error_naming_no_request_ends_the_socket_for_every_waiting_read() {
        let (socket, input) = host(Duration::from_secs(5));
        let link = ReadLink::start(socket, input, ()).unwrap();
        thread::scope(|scope| {
            let waiting = scope.spawn(|| list(&link, "slow"));
            thread::sleep(Duration::from_millis(100));
            let orphan = list(&link, "orphan").unwrap_err();
            assert_eq!(orphan.kind(), io::ErrorKind::ConnectionAborted);
            assert_eq!(
                waiting.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
        });
        assert!(!link.usable());
    }

    #[test]
    fn the_pool_reuses_a_link_and_replaces_a_lost_one_for_an_idempotent_read() {
        let pool = Pool::<()>::new();
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            let (socket, input) = host(Duration::ZERO);
            ReadLink::start(socket, input, ())
        };
        for n in 0..3 {
            assert_eq!(
                pool.with("host", true, open, |link| list(link, &format!("r{n}")))
                    .unwrap(),
                format!("r{n}")
            );
        }
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        // The host goes away under the cached link after the request left: an
        // idempotent read runs again on a new link.
        let tries = AtomicUsize::new(0);
        let read = |link: &ReadLink<()>| {
            let result = list(link, "again");
            if tries.fetch_add(1, Ordering::Relaxed) == 0 {
                link.close();
                return Err(lost());
            }
            result
        };
        assert_eq!(pool.with("host", true, open, read).unwrap(), "again");
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        assert_eq!(opened.load(Ordering::Relaxed), 2);
        // A read that may not run twice is not sent again once it left...
        tries.store(0, Ordering::Relaxed);
        assert_eq!(
            pool.with("host", false, open, read).unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // ...but is when it never left, as on a cached link that was dead
        // when it wrote (see the test of that below).
        pool.with("host", true, open, |link| list(link, "fresh"))
            .unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 3);
        let writes = AtomicUsize::new(0);
        let unsent = pool.with("host", false, open, |link| {
            if writes.fetch_add(1, Ordering::Relaxed) == 0 {
                link.close();
                return Err(super::unsent());
            }
            list(link, "unsent")
        });
        assert_eq!(unsent.unwrap(), "unsent");
        assert_eq!(writes.load(Ordering::Relaxed), 2);
        assert_eq!(opened.load(Ordering::Relaxed), 4);
        // Closing drops the cached link; the next read opens one.
        pool.close_except(None);
        pool.with("host", true, open, |link| list(link, "after close"))
            .unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 5);
        // So does closing the one host, as removing its pairing does.
        pool.close("host");
        pool.with("host", true, open, |link| list(link, "after removal"))
            .unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn a_read_on_a_socket_that_cannot_send_says_it_never_left() {
        let (socket, input) = host(Duration::ZERO);
        let link = ReadLink::start(socket, input, ()).unwrap();
        link.writer
            .lock()
            .unwrap()
            .shutdown(Shutdown::Write)
            .unwrap();
        assert_eq!(
            list(&link, "unsent").unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
        assert!(!link.usable());
    }

    #[test]
    fn a_read_the_host_never_answers_times_out_and_ends_the_socket() {
        let (socket, input) = host(Duration::ZERO);
        let link = ReadLink::start_with(socket, input, (), quick()).unwrap();
        let started = Instant::now();
        assert_eq!(
            list(&link, "silent").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(started.elapsed() >= quick().answer);
        assert!(!link.usable());
    }

    #[test]
    fn an_answer_that_keeps_coming_is_not_cut_off_by_the_wait_for_one_frame() {
        let (socket, _host) = UnixStream::pair().unwrap();
        let input = BufReader::new(socket.try_clone().unwrap());
        let link = ReadLink::start(socket, input, ()).unwrap();
        let mut pages = 0;
        let mut waits = 0;
        let id = "history";
        let frame = Client::Discover {
            id: id.into(),
            projects: None,
        };
        let mut replies = std::iter::repeat_n(
            Server::Discovered {
                id: id.into(),
                scope: crate::host_protocol::Scope {
                    project: "/p".into(),
                    route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                },
                rows: Vec::new(),
            },
            12,
        )
        .chain(std::iter::once(Server::DiscoveredEnd {
            id: id.into(),
            errors: Vec::new(),
            directory: None,
        }));
        let timeout = quick().answer;
        link.exchange(
            &frame,
            |wait| {
                // Verify the budget of every receive without scheduling a sender.
                assert_eq!(wait, timeout, "wait for frame {}", waits + 1);
                waits += 1;
                replies.next().ok_or(RecvTimeoutError::Disconnected)
            },
            timeout,
            &mut |frame| match frame {
                Server::Discovered { .. } => {
                    pages += 1;
                    None
                }
                Server::DiscoveredEnd { .. } => Some(Ok(())),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(pages, 12);
        assert_eq!(waits, 13);
        assert!(link.usable());
    }

    #[test]
    fn a_link_replaced_for_its_age_finishes_the_reads_still_on_it() {
        let pool = Pool::<()>::new();
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            let (socket, input) = host(Duration::from_millis(400));
            ReadLink::start_with(
                socket,
                input,
                (),
                Timing {
                    answer: Duration::from_secs(5),
                    max_age: Duration::from_millis(100),
                    idle: Duration::from_secs(5),
                },
            )
        };
        thread::scope(|scope| {
            let slow = scope.spawn(|| pool.with("host", false, open, |link| list(link, "slow")));
            thread::sleep(Duration::from_millis(200));
            // The first link is now too old: this read gets a new one, and
            // the slow read on the old one still gets its answer.
            assert_eq!(
                pool.with("host", false, open, |link| list(link, "new"))
                    .unwrap(),
                "new"
            );
            assert_eq!(slow.join().unwrap().unwrap(), "slow");
        });
        assert_eq!(opened.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn reads_waiting_for_an_open_share_its_failure() {
        let pool = Pool::<()>::new();
        let (opens, started) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let open = || {
            opens.fetch_add(1, Ordering::Relaxed);
            // Fail only once every read has asked, and the others wait.
            while started.load(Ordering::Relaxed) < 4 {
                thread::sleep(Duration::from_millis(10));
            }
            thread::sleep(Duration::from_millis(200));
            Err::<ReadLink<()>, _>(io::Error::new(
                io::ErrorKind::TimedOut,
                "The OX host did not answer.",
            ))
        };
        thread::scope(|scope| {
            let reads: Vec<_> = (0..4)
                .map(|_| {
                    let (pool, open, started) = (&pool, &open, &started);
                    scope.spawn(move || {
                        started.fetch_add(1, Ordering::Relaxed);
                        pool.with("host", true, open, |link| list(link, "x"))
                    })
                })
                .collect();
            for read in reads {
                assert_eq!(
                    read.join().unwrap().unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
            }
        });
        assert_eq!(opens.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_read_sent_near_the_end_of_the_idle_time_still_gets_its_answer() {
        let (socket, input) = host(Duration::from_millis(400));
        let link = ReadLink::start_with(
            socket,
            input,
            (),
            Timing {
                answer: Duration::from_secs(5),
                max_age: MAX_AGE,
                idle: Duration::from_millis(300),
            },
        )
        .unwrap();
        // The answer comes after the idle time has run out with no frame.
        assert_eq!(list(&link, "slow").unwrap(), "slow");
        assert!(link.usable());
    }

    #[test]
    fn an_opener_that_panics_does_not_leave_the_host_waiting() {
        let pool = Pool::<()>::new();
        let started = AtomicUsize::new(0);
        let panicking = || -> io::Result<ReadLink<()>> {
            while started.load(Ordering::Relaxed) < 2 {
                thread::sleep(Duration::from_millis(10));
            }
            thread::sleep(Duration::from_millis(200));
            panic!("opener failed");
        };
        thread::scope(|scope| {
            let (pool, started) = (&pool, &started);
            let opener = scope.spawn(move || {
                started.fetch_add(1, Ordering::Relaxed);
                pool.with("host", true, panicking, |link| list(link, "x"))
            });
            let waiter = scope.spawn(move || {
                thread::sleep(Duration::from_millis(50));
                started.fetch_add(1, Ordering::Relaxed);
                pool.with("host", true, panicking, |link| list(link, "x"))
            });
            assert!(opener.join().is_err());
            assert!(waiter.join().unwrap().is_err());
        });
        // The next read opens again and gets its answer.
        let open = || {
            let (socket, input) = host(Duration::ZERO);
            ReadLink::start(socket, input, ())
        };
        assert_eq!(
            pool.with("host", true, open, |link| list(link, "after"))
                .unwrap(),
            "after"
        );
    }

    #[test]
    fn a_read_does_not_reopen_a_link_closed_under_it() {
        let pool = Pool::<()>::new();
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            let (socket, input) = host(Duration::from_millis(300));
            ReadLink::start(socket, input, ())
        };
        pool.with("host", true, open, |link| list(link, "first"))
            .unwrap();
        thread::scope(|scope| {
            let read = scope.spawn(|| pool.with("host", true, open, |link| list(link, "slow")));
            thread::sleep(Duration::from_millis(100));
            pool.close_except(None);
            assert_eq!(
                read.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
        });
        assert_eq!(opened.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_link_nobody_uses_closes_after_its_idle_time() {
        let (socket, input) = host(Duration::ZERO);
        let link = ReadLink::start_with(
            socket,
            input,
            (),
            Timing {
                answer: Duration::from_secs(5),
                max_age: MAX_AGE,
                idle: Duration::from_millis(200),
            },
        )
        .unwrap();
        list(&link, "used").unwrap();
        let started = Instant::now();
        while link.usable() {
            assert!(started.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(20));
        }
        assert!(started.elapsed() >= Duration::from_millis(150));
    }

    #[test]
    fn retire_if_lets_active_reads_finish_and_refreshes_next_read() {
        let pool = Pool::<usize>::new();
        let opened = AtomicUsize::new(0);
        let open = || {
            let generation = opened.fetch_add(1, Ordering::Relaxed) + 1;
            let delay = if generation == 1 {
                Duration::from_millis(250)
            } else {
                Duration::ZERO
            };
            let (socket, input) = host(delay);
            ReadLink::start(socket, input, generation)
        };
        // Warm slot with generation 1.
        let first_gen = pool
            .with("host", true, open, |link| {
                list(link, "warm")?;
                Ok(link.hello)
            })
            .unwrap();
        assert_eq!(first_gen, 1);

        // Non-matching predicate keeps generation 1 in the pool.
        pool.retire_if("host", |generation| *generation != 1);

        thread::scope(|scope| {
            let in_flight = scope.spawn(|| {
                pool.with("host", false, open, |link| {
                    let answer = list(link, "in-flight")?;
                    Ok((link.hello, answer))
                })
            });
            thread::sleep(Duration::from_millis(75));
            // Retire generation 1 while the slow read is still active.
            pool.retire_if("host", |generation| *generation == 1);
            // A subsequent read opens generation 2 without aborting generation 1.
            let fresh_gen = pool
                .with("host", false, open, |link| {
                    list(link, "fresh")?;
                    Ok(link.hello)
                })
                .unwrap();
            assert_eq!(fresh_gen, 2);
            // The in-flight read on generation 1 still completes cleanly.
            assert_eq!(in_flight.join().unwrap().unwrap(), (1, "in-flight".into()));
        });
        assert_eq!(opened.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn run_project_action_never_auto_retries_on_reused_link_after_dropped_reply() {
        let pool = Pool::<()>::new();
        let opened = AtomicUsize::new(0);
        let action_runs = Arc::new(AtomicUsize::new(0));
        let open = || {
            let conn_num = opened.fetch_add(1, Ordering::SeqCst) + 1;
            let runs = Arc::clone(&action_runs);
            let (client, host_sock) = UnixStream::pair().unwrap();
            thread::spawn(move || {
                use std::io::BufRead as _;
                let input = BufReader::new(host_sock.try_clone().unwrap());
                let mut out = host_sock;
                for line in input.lines() {
                    let Ok(line) = line else { break };
                    let Ok(frame) = serde_json::from_str::<Client>(&line) else {
                        continue;
                    };
                    match frame {
                        Client::ListProcesses { id } => {
                            let mut buf = serde_json::to_vec(&Server::Processes {
                                id,
                                processes: Vec::new(),
                            })
                            .unwrap();
                            buf.push(b'\n');
                            let _ = out.write_all(&buf);
                        }
                        Client::RunProjectAction { id, .. } => {
                            runs.fetch_add(1, Ordering::SeqCst);
                            if conn_num == 1 {
                                // Simulate connection drop AFTER receiving the side-effectful action!
                                let _ = out.shutdown(Shutdown::Both);
                                break;
                            }
                            let mut buf = serde_json::to_vec(&Server::ProjectActionResult {
                                id,
                                project: "/repo".into(),
                                action: "deploy".into(),
                                outcome: crate::host_protocol::ProjectActionOutcome::Completed {
                                    exit_code: Some(0),
                                    output: Some("deployed".into()),
                                    host: None,
                                    duration_ms: 5,
                                },
                            })
                            .unwrap();
                            buf.push(b'\n');
                            let _ = out.write_all(&buf);
                        }
                        _ => {}
                    }
                }
            });
            let input = BufReader::new(client.try_clone().unwrap());
            ReadLink::start(client, input, ())
        };

        // Warm the pool so the next request reuses an established (`!held.fresh`) link.
        let open_ref = &open;
        pool.with("host", true, open_ref, |link| list(link, "warm"))
            .unwrap();
        assert_eq!(opened.load(Ordering::SeqCst), 1);

        // Execute `RunProjectAction` with `retry = false`: when the socket drops after
        // the request was sent, it MUST fail with `ConnectionAborted` and NEVER auto-retry!
        let err = pool
            .with("host", false, open_ref, |link| {
                let id = "act-1";
                link.request(
                    &Client::RunProjectAction {
                        id: id.into(),
                        project: "/repo".into(),
                        checkout: None,
                        action: "deploy".into(),
                        automatic: false,
                        approved_sha256: None,
                    },
                    id,
                    |frame| match frame {
                        Server::ProjectActionResult { outcome, .. } => Some(Ok(outcome)),
                        Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                        _ => None,
                    },
                )
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            action_runs.load(Ordering::SeqCst),
            1,
            "side-effectful RunProjectAction must NEVER execute twice on a dropped reply"
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }
}
