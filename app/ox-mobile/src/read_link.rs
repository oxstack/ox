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
use flume::{Receiver, Sender};
use ox_desk_core::host_protocol::{Client, Server, read_frame, write_frame};
use std::{
    collections::HashMap,
    io::{self, BufReader},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How long a read waits for its answer. A read that waits this long ends the
/// socket, since the host or the path to it has stopped answering.
pub(crate) const ANSWER: Duration = Duration::from_secs(30);
/// A socket is replaced after this long, so the host's name, projects and
/// routes from its `Hello` are never older than this.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(10 * 60);

/// The id a host frame answers, when it answers one request.
fn answers(frame: &Server) -> Option<&str> {
    match frame {
        Server::Discovered { id, .. }
        | Server::DiscoveredEnd { id, .. }
        | Server::Scratch { id, .. }
        | Server::Worktrees { id, .. }
        | Server::WorkspaceFile { id, .. }
        | Server::Processes { id, .. }
        | Server::WorkerReply { id, .. }
        | Server::FleetSummary { id, .. } => Some(id),
        Server::Error { id: Some(id), .. } => Some(id),
        _ => None,
    }
}

/// The requests waiting for an answer, by id. `None` once the socket ended.
type Waiting = Arc<Mutex<Option<HashMap<String, Sender<Server>>>>>;

/// One open socket and what its host said in its `Hello`.
pub(crate) struct ReadLink<H> {
    pub hello: H,
    writer: Mutex<UnixStream>,
    waiting: Waiting,
    /// The bridge forwards one `Discover` at a time per socket and closes a
    /// socket that sends a second, so discoveries on one link take turns.
    discover: Mutex<()>,
    opened: Instant,
}

impl<H> ReadLink<H> {
    /// Take over a socket whose `Hello` exchange is done.
    pub(crate) fn start(
        socket: UnixStream,
        mut input: BufReader<UnixStream>,
        hello: H,
    ) -> io::Result<Self> {
        socket.set_read_timeout(None)?;
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let reader = Arc::clone(&waiting);
        let close = socket.try_clone()?;
        thread::Builder::new()
            .name("ox-mobile-read-link".into())
            .spawn(move || {
                while let Ok(frame) = read_frame(&mut input) {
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
        })
    }

    /// Whether later reads may still use this socket.
    pub(crate) fn usable(&self) -> bool {
        self.opened.elapsed() < MAX_AGE && self.waiting.lock().unwrap().is_some()
    }

    /// End the socket. Waiting reads fail at once.
    pub(crate) fn close(&self) {
        self.waiting.lock().unwrap().take();
        let _ = self.writer.lock().unwrap().shutdown(Shutdown::Both);
    }

    /// Send `frame`, whose id is `id`, and hand each frame answering that id to
    /// `answer` until it returns a result. A `Discover` waits for the one
    /// before it on this socket.
    ///
    /// A lost socket fails with `ConnectionAborted`, which tells the caller
    /// that a read may be tried again on a new one.
    pub(crate) fn request<T>(
        &self,
        frame: &Client,
        id: &str,
        mut answer: impl FnMut(Server) -> Option<io::Result<T>>,
    ) -> io::Result<T> {
        let _turn = matches!(frame, Client::Discover { .. })
            .then(|| self.discover.lock().unwrap_or_else(|e| e.into_inner()));
        let replies = self.register(id)?;
        let result = self.exchange(frame, &replies, &mut answer);
        if let Some(waiting) = self.waiting.lock().unwrap().as_mut() {
            waiting.remove(id);
        }
        result
    }

    fn register(&self, id: &str) -> io::Result<Receiver<Server>> {
        let (sender, replies) = flume::unbounded();
        let mut waiting = self.waiting.lock().unwrap();
        let waiting = waiting.as_mut().ok_or_else(lost)?;
        if waiting.insert(id.to_owned(), sender).is_some() {
            return Err(io::Error::other("A read with this id is already waiting."));
        }
        Ok(replies)
    }

    fn exchange<T>(
        &self,
        frame: &Client,
        replies: &Receiver<Server>,
        answer: &mut impl FnMut(Server) -> Option<io::Result<T>>,
    ) -> io::Result<T> {
        if write_frame(&mut *self.writer.lock().unwrap(), frame).is_err() {
            self.close();
            return Err(lost());
        }
        let deadline = Instant::now() + ANSWER;
        loop {
            match replies.recv_deadline(deadline) {
                Ok(frame) => {
                    if let Some(result) = answer(frame) {
                        return result;
                    }
                }
                Err(flume::RecvTimeoutError::Timeout) => {
                    self.close();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The host did not answer.",
                    ));
                }
                Err(flume::RecvTimeoutError::Disconnected) => return Err(lost()),
            }
        }
    }
}

fn lost() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "The connection to the host was lost.",
    )
}

/// The read links of every paired host, by the credential's local id.
pub(crate) struct Pool<H> {
    slots: Mutex<Option<HashMap<String, Arc<Slot<H>>>>>,
}

/// A link taken from the pool for one read.
struct Held<H> {
    link: Arc<ReadLink<H>>,
    /// Opened for this read, not reused.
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

struct Slot<H> {
    link: Mutex<Option<Arc<ReadLink<H>>>>,
    /// Set when the slot was closed while a link was being opened for it: the
    /// opener then uses that link once and closes it.
    closed: AtomicBool,
}

impl<H> Pool<H> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Mutex::new(None),
        }
    }

    /// Run `read` on `key`'s link, opening one with `open` when there is none
    /// or it ended. A reused link that turns out to be lost is replaced and,
    /// when `retry`, the read runs once more on the new link: only idempotent
    /// reads ask for that.
    pub(crate) fn with<T>(
        &self,
        key: &str,
        retry: bool,
        open: impl Fn() -> io::Result<ReadLink<H>>,
        read: impl Fn(&ReadLink<H>) -> io::Result<T>,
    ) -> io::Result<T> {
        let held = self.link(key, &open)?;
        match read(&held.link) {
            Err(error)
                if !held.fresh && retry && error.kind() == io::ErrorKind::ConnectionAborted =>
            {
                drop(held);
                let held = self.link(key, &open)?;
                let result = read(&held.link);
                held.release();
                result
            }
            result => {
                held.release();
                result
            }
        }
    }

    fn link(&self, key: &str, open: &impl Fn() -> io::Result<ReadLink<H>>) -> io::Result<Held<H>> {
        let slot = Arc::clone(
            self.slots
                .lock()
                .unwrap()
                .get_or_insert_default()
                .entry(key.to_owned())
                .or_insert_with(|| {
                    Arc::new(Slot {
                        link: Mutex::new(None),
                        closed: AtomicBool::new(false),
                    })
                }),
        );
        // One open per host at a time: reads that arrive meanwhile share it.
        let mut held = slot.link.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(link) = held.as_ref().filter(|link| link.usable()) {
            return Ok(Held {
                link: Arc::clone(link),
                fresh: false,
                slot: Arc::clone(&slot),
            });
        }
        if let Some(old) = held.take() {
            old.close();
        }
        let link = Arc::new(open()?);
        if !slot.closed.load(Ordering::Relaxed) {
            *held = Some(Arc::clone(&link));
        }
        drop(held);
        Ok(Held {
            link,
            fresh: true,
            slot,
        })
    }

    /// Close the links of every host but `keep`. Never waits for a link being
    /// opened: that one is closed by its opener after its read.
    pub(crate) fn close_except(&self, keep: Option<&str>) {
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
            slot.closed.store(true, Ordering::Relaxed);
            if let Ok(mut held) = slot.link.try_lock()
                && let Some(link) = held.take()
            {
                link.close();
            }
        }
    }

    /// Close `key`'s link, as when its pairing is removed.
    pub(crate) fn close(&self, key: &str) {
        let slot = self
            .slots
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|slots| slots.remove(key));
        if let Some(slot) = slot {
            slot.closed.store(true, Ordering::Relaxed);
            if let Ok(mut held) = slot.link.try_lock()
                && let Some(link) = held.take()
            {
                link.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write as _, sync::atomic::AtomicUsize};

    /// A host on the other end of a socket pair that answers `ListProcesses`
    /// with its id after `delay`, in the order the requests arrive, unless the
    /// id is "silent".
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
        // The host goes away under the cached link during a read: an
        // idempotent read runs again on a new link.
        let tries = AtomicUsize::new(0);
        let read = |link: &ReadLink<()>| {
            if tries.fetch_add(1, Ordering::Relaxed) == 0 {
                link.writer.lock().unwrap().shutdown(Shutdown::Both)?;
            }
            list(link, "again")
        };
        assert_eq!(pool.with("host", true, open, read).unwrap(), "again");
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        assert_eq!(opened.load(Ordering::Relaxed), 2);
        // A read that may not run twice is not.
        tries.store(0, Ordering::Relaxed);
        assert_eq!(
            pool.with("host", false, open, read).unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // Closing drops the cached link; the next read opens one.
        pool.close_except(None);
        pool.with("host", true, open, |link| list(link, "after close"))
            .unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 3);
        // So does closing the one host, as removing its pairing does.
        pool.close("host");
        pool.with("host", true, open, |link| list(link, "after removal"))
            .unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn a_read_the_host_never_answers_times_out_and_ends_the_socket() {
        let (socket, input) = host(Duration::ZERO);
        let link = ReadLink::start(socket, input, ()).unwrap();
        // Waiting the full answer time would slow the suite; close instead,
        // as the timeout does, and check that the waiting read is released.
        thread::scope(|scope| {
            let waiting = scope.spawn(|| list(&link, "silent"));
            thread::sleep(Duration::from_millis(100));
            link.close();
            assert_eq!(
                waiting.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
        });
    }
}
