//! Host terminal effects and delivery to the device operating the PTY.
use crate::{
    server::App,
    terminal_protocol::{CLIPBOARD_ANSWER_TIME, TerminalNotice},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_pty::{ClipboardLocation, PromptEvent, TerminalEffect, TerminalHooks};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, broadcast},
    time::Instant,
};

const LONG_COMMAND: Duration = Duration::from_secs(10);
const MAX_CLIPBOARD_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Notice {
    pub(super) recipient: Option<u64>,
    pub(super) value: TerminalNotice,
}

#[derive(Clone)]
pub(super) struct Effects(Arc<State>);

struct State {
    notices: broadcast::Sender<Notice>,
    next_id: AtomicU64,
    active: Mutex<Vec<u64>>,
    phones: Mutex<BTreeSet<String>>,
    metadata: Mutex<Metadata>,
    read: Mutex<Option<ReadRequest>>,
    /// Wakes the effect loop when a pending read loses its recipient.
    read_changed: Notify,
}

#[derive(Default)]
struct Metadata {
    title: Option<String>,
    cwd: Option<PathBuf>,
}

struct ReadRequest {
    id: u64,
    recipient: u64,
    location: ClipboardLocation,
    deadline: Instant,
}

pub(super) enum Effect {
    Terminal(TerminalEffect),
    ClipboardWrite(u64, String),
    ClipboardRead(u64, ClipboardLocation),
}

pub(super) fn hooks(effects: &Effects) -> (TerminalHooks, flume::Receiver<Effect>) {
    let (tx, queue) = flume::bounded(128);
    let events = tx.clone();
    let writes = tx.clone();
    let write_owner = effects.clone();
    let read_owner = effects.clone();
    (
        TerminalHooks {
            effect: Some(Box::new(move |event| {
                let _ = events.try_send(Effect::Terminal(event));
            })),
            clipboard_write: Some(Box::new(move |request| {
                let text = if request.contents.is_empty() {
                    String::new()
                } else {
                    let Some(plain) = request.contents.into_iter().find(|item| {
                        item.mime == "text/plain" || item.mime.starts_with("text/plain;")
                    }) else {
                        return false;
                    };
                    if plain.data.len() > MAX_CLIPBOARD_BYTES {
                        return false;
                    }
                    let Ok(text) = String::from_utf8(plain.data) else {
                        return false;
                    };
                    text
                };
                write_owner.recipient().is_some_and(|recipient| {
                    writes
                        .try_send(Effect::ClipboardWrite(recipient, text))
                        .is_ok()
                })
            })),
            clipboard_read: Some(Box::new(move |request| {
                // Ghostty's callback reply is synchronous. Notify the UI and
                // send an OSC 52 response separately only after it consents.
                if !request.list_available
                    && request.program.is_empty()
                    && request
                        .mimes
                        .iter()
                        .all(|mime| mime.starts_with("text/plain"))
                    && let Some(recipient) = read_owner.recipient()
                    && tx
                        .try_send(Effect::ClipboardRead(recipient, request.location))
                        .is_ok()
                {
                    ox_pty::ClipboardReadDecision::DeferOsc52
                } else {
                    ox_pty::ClipboardReadDecision::Deny
                }
            })),
        },
        queue,
    )
}

impl Default for Effects {
    fn default() -> Self {
        Self(Arc::new(State {
            notices: broadcast::channel(32).0,
            next_id: AtomicU64::new(1),
            active: Mutex::default(),
            phones: Mutex::default(),
            metadata: Mutex::default(),
            read: Mutex::default(),
            read_changed: Notify::new(),
        }))
    }
}

pub(super) struct Attachment {
    effects: Effects,
    pub(super) id: u64,
}

impl Attachment {
    pub(super) fn activate(&self) {
        let mut active = self.effects.0.active.lock().unwrap();
        if active.last() != Some(&self.id) {
            active.retain(|id| *id != self.id);
            active.push(self.id);
        }
    }

    pub(super) fn deactivate(&self) {
        self.effects
            .0
            .active
            .lock()
            .unwrap()
            .retain(|id| *id != self.id);
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.effects.0.notices.subscribe()
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.deactivate();
        // Nobody can answer this read any more. The effect loop completes it
        // with an empty reply so the program does not wait for one forever.
        let mut read = self.effects.0.read.lock().unwrap();
        if let Some(read) = read.as_mut().filter(|read| read.recipient == self.id) {
            read.deadline = Instant::now();
            self.effects.0.read_changed.notify_one();
        }
    }
}

impl Effects {
    pub(super) fn launch_attachment(&self, device: Option<&str>) -> Attachment {
        let attachment = self.attach(device);
        attachment.activate();
        attachment
    }

    pub(super) fn attach(&self, device: Option<&str>) -> Attachment {
        if let Some(device) = device {
            self.0.phones.lock().unwrap().insert(device.to_owned());
        }
        Attachment {
            effects: self.clone(),
            id: self.0.next_id.fetch_add(1, Ordering::Relaxed),
        }
    }

    fn recipient(&self) -> Option<u64> {
        self.0.active.lock().unwrap().last().copied()
    }

    pub(super) fn location(&self) -> (Option<PathBuf>, Option<String>) {
        let state = self.0.metadata.lock().unwrap();
        (state.cwd.clone(), state.title.clone())
    }

    fn notify(&self, recipient: Option<u64>, value: TerminalNotice) {
        let _ = self.0.notices.send(Notice { recipient, value });
    }

    fn push(&self, app: &App, failed: bool) {
        let devices = self.0.phones.lock().unwrap().iter().cloned().collect();
        tokio::spawn(crate::push::terminal::finished(
            app.clone(),
            devices,
            failed,
        ));
    }

    /// Handles terminal effects until the terminal ends. `reply` writes an
    /// OSC 52 answer that no client gave to the program's input.
    pub(super) async fn watch<F: Future<Output = ()>>(
        &self,
        app: &App,
        queue: flume::Receiver<Effect>,
        reply: impl Fn(Vec<u8>) -> F,
    ) {
        let mut command = None;
        let mut noticed = false;
        loop {
            let deadline = self
                .0
                .read
                .lock()
                .unwrap()
                .as_ref()
                .map(|read| read.deadline);
            let effect = tokio::select! {
                effect = queue.recv_async() => match effect {
                    Ok(effect) => effect,
                    Err(_) => break,
                },
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                    if deadline.is_some() =>
                {
                    if let Some(bytes) = self.expire(Instant::now()) {
                        reply(bytes).await;
                    }
                    continue;
                }
                () = self.0.read_changed.notified() => continue,
            };
            match effect {
                Effect::Terminal(TerminalEffect::Bell) => {
                    self.notify(None, TerminalNotice::Bell);
                }
                Effect::Terminal(TerminalEffect::TitleChanged(title)) => {
                    let title = plain(&title, 256);
                    self.0.metadata.lock().unwrap().title = Some(title.clone());
                    self.notify(None, TerminalNotice::Title { title });
                }
                Effect::Terminal(TerminalEffect::WorkingDirectoryChanged(uri)) => {
                    self.0.metadata.lock().unwrap().cwd = directory(&uri);
                }
                Effect::Terminal(TerminalEffect::Notification { title, body }) => {
                    self.notify(
                        None,
                        TerminalNotice::Notification {
                            title: plain(&title, 256),
                            body: plain(&body, 1024),
                        },
                    );
                    self.push(app, false);
                    noticed = true;
                }
                Effect::Terminal(TerminalEffect::Prompt(PromptEvent::OutputStart { .. })) => {
                    command = Some(Instant::now());
                    noticed = false;
                }
                Effect::Terminal(TerminalEffect::Prompt(PromptEvent::CommandEnd {
                    exit_code,
                    ..
                })) => {
                    let failed = exit_code.is_some_and(|code| code != 0);
                    if command
                        .take()
                        .is_some_and(|start| start.elapsed() >= LONG_COMMAND)
                        && (!noticed || failed)
                    {
                        self.push(app, failed);
                    }
                }
                Effect::Terminal(TerminalEffect::Prompt(_)) => {}
                Effect::ClipboardWrite(recipient, text) => {
                    self.notify(Some(recipient), TerminalNotice::ClipboardWrite { text });
                }
                Effect::ClipboardRead(recipient, location) => {
                    // Queue any superseded read's empty reply before exposing
                    // the next notice so an eager client reply cannot overtake
                    // it on the PTY input channel.
                    if let Some(bytes) = self.supersede_read() {
                        reply(bytes).await;
                    }
                    if let Some(bytes) = self.request_read(recipient, location) {
                        reply(bytes).await;
                    }
                }
            }
        }
    }

    /// Takes any unanswered clipboard read and returns its empty reply so the
    /// caller can queue it before exposing a replacement request.
    fn supersede_read(&self) -> Option<Vec<u8>> {
        let earlier = self.0.read.lock().unwrap().take()?;
        Some(osc52(earlier.location, ""))
    }

    /// Asks the recipient for consent, or returns an empty reply when the
    /// recipient is no longer active. Expects any earlier read to have been
    /// superseded first so every deferred read gets one reply in order.
    fn request_read(&self, recipient: u64, location: ClipboardLocation) -> Option<Vec<u8>> {
        let mut pending = self.0.read.lock().unwrap();
        debug_assert!(pending.is_none());
        if self.0.active.lock().unwrap().contains(&recipient) {
            let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
            *pending = Some(ReadRequest {
                id,
                recipient,
                location,
                deadline: Instant::now() + CLIPBOARD_ANSWER_TIME,
            });
            drop(pending);
            self.notify(Some(recipient), TerminalNotice::ClipboardRead { id });
            None
        } else {
            Some(osc52(location, ""))
        }
    }

    /// Completes a read whose answer time has passed with an empty reply.
    fn expire(&self, now: Instant) -> Option<Vec<u8>> {
        let mut pending = self.0.read.lock().unwrap();
        let read = pending.take_if(|read| read.deadline <= now)?;
        Some(osc52(read.location, ""))
    }

    pub(super) fn clipboard_reply(&self, recipient: u64, id: u64, text: Option<&str>) -> Vec<u8> {
        let mut pending = self.0.read.lock().unwrap();
        let Some(read) = pending.take_if(|read| {
            read.recipient == recipient && read.id == id && Instant::now() < read.deadline
        }) else {
            return Vec::new();
        };
        let text = text
            .filter(|text| text.len() <= MAX_CLIPBOARD_BYTES)
            .unwrap_or_default();
        osc52(read.location, text)
    }
}

fn osc52(location: ClipboardLocation, text: &str) -> Vec<u8> {
    let location = match location {
        ClipboardLocation::Standard => 'c',
        ClipboardLocation::Selection => 's',
        ClipboardLocation::Primary => 'p',
    };
    format!("\x1b]52;{location};{}\x1b\\", STANDARD.encode(text)).into_bytes()
}

fn plain(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn directory(value: &str) -> Option<PathBuf> {
    let raw = Path::new(value);
    let path = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        let mut uri = url::Url::parse(value).ok()?;
        if uri.scheme() != "file" || !uri.username().is_empty() || uri.password().is_some() {
            return None;
        }
        // A terminal usually identifies this host by its network hostname.
        uri.set_host(Some("localhost")).ok()?;
        uri.to_file_path().ok()?
    };
    path.canonicalize().ok().filter(|path| path.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_pty::{ClipboardContent, ClipboardRead, ClipboardWrite};

    #[test]
    fn clipboard_effects_capture_the_operator_and_ignore_a_passive_attach() {
        let effects = Effects::default();
        let first = effects.launch_attachment(Some("first"));
        let (mut hooks, queue) = hooks(&effects);
        let other = effects.attach(Some("other"));
        let accepted = hooks.clipboard_write.as_mut().unwrap()(ClipboardWrite {
            location: ClipboardLocation::Standard,
            program: String::new(),
            contents: vec![ClipboardContent {
                mime: "text/plain".into(),
                data: b"terminal text".to_vec(),
            }],
        });
        assert!(accepted);
        other.activate();
        assert!(matches!(
            queue.try_recv(),
            Ok(Effect::ClipboardWrite(recipient, text))
                if recipient == first.id && text == "terminal text"
        ));
        drop(other);
        assert_eq!(effects.recipient(), Some(first.id));
        let response = hooks.clipboard_read.as_mut().unwrap()(ClipboardRead {
            location: ClipboardLocation::Standard,
            program: String::new(),
            mimes: vec!["text/plain".into()],
            list_available: false,
        });
        assert!(matches!(
            response,
            ox_pty::ClipboardReadDecision::DeferOsc52
        ));
        assert!(matches!(
            queue.try_recv(),
            Ok(Effect::ClipboardRead(recipient, ClipboardLocation::Standard))
                if recipient == first.id
        ));
    }

    #[test]
    fn approval_token_can_be_used_only_once_by_the_requested_attachment() {
        let effects = Effects::default();
        let client = effects.attach(None);
        let another = effects.attach(None);
        *effects.0.read.lock().unwrap() = Some(ReadRequest {
            id: 42,
            recipient: client.id,
            location: ClipboardLocation::Standard,
            deadline: Instant::now() + CLIPBOARD_ANSWER_TIME,
        });
        assert!(
            effects
                .clipboard_reply(another.id, 42, Some("abc"))
                .is_empty()
        );
        assert_eq!(
            effects.clipboard_reply(client.id, 42, Some("abc")),
            b"\x1b]52;c;YWJj\x1b\\"
        );
        assert!(
            effects
                .clipboard_reply(client.id, 42, Some("abc"))
                .is_empty()
        );
    }

    fn deferred(effects: &Effects, recipient: u64) -> u64 {
        let mut notices = effects.0.notices.subscribe();
        assert!(
            effects
                .request_read(recipient, ClipboardLocation::Standard)
                .is_none()
        );
        match notices.try_recv().unwrap().value {
            TerminalNotice::ClipboardRead { id } => id,
            _ => panic!("expected a clipboard read notice"),
        }
    }

    const EMPTY: &[u8] = b"\x1b]52;c;\x1b\\";

    #[tokio::test(start_paused = true)]
    async fn an_expired_read_gets_one_empty_reply_and_ignores_a_late_answer() {
        for late in [Some("secret"), None] {
            let effects = Effects::default();
            let client = effects.launch_attachment(None);
            let id = deferred(&effects, client.id);
            tokio::time::advance(CLIPBOARD_ANSWER_TIME).await;
            assert_eq!(effects.expire(Instant::now()).as_deref(), Some(EMPTY));
            assert!(effects.expire(Instant::now()).is_none());
            // Neither a late approval nor a late denial writes anything.
            assert!(effects.clipboard_reply(client.id, id, late).is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answered_read_never_expires_into_a_second_reply() {
        let effects = Effects::default();
        let client = effects.launch_attachment(None);
        let id = deferred(&effects, client.id);
        assert_eq!(effects.clipboard_reply(client.id, id, None), EMPTY);
        tokio::time::advance(CLIPBOARD_ANSWER_TIME).await;
        assert!(effects.expire(Instant::now()).is_none());
        assert!(effects.clipboard_reply(client.id, id, Some("x")).is_empty());
    }

    #[test]
    fn a_read_that_replaces_an_unanswered_one_completes_it_first() {
        let effects = Effects::default();
        let client = effects.launch_attachment(None);
        let first = deferred(&effects, client.id);
        assert_eq!(effects.supersede_read().as_deref(), Some(EMPTY));
        assert!(
            effects
                .clipboard_reply(client.id, first, Some("x"))
                .is_empty()
        );
        assert!(
            effects
                .request_read(client.id, ClipboardLocation::Primary)
                .is_none()
        );
        let passive = effects.attach(None);
        assert_eq!(
            effects.supersede_read().as_deref(),
            Some(b"\x1b]52;p;\x1b\\".as_slice())
        );
        assert_eq!(
            effects
                .request_read(passive.id, ClipboardLocation::Selection)
                .as_deref(),
            Some(b"\x1b]52;s;\x1b\\".as_slice())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_superseded_read_queues_its_empty_reply_before_notifying_the_next_read() {
        let (_directory, _, app) = super::super::tests::app();
        let effects = Effects::default();
        let client = effects.launch_attachment(None);
        let (tx, queue) = flume::unbounded();
        let (written, replies) = flume::unbounded();
        let input_lock = Arc::new(tokio::sync::Mutex::new(()));
        let reply_started = Arc::new(Notify::new());

        let watcher = effects.clone();
        let watch_app = app.clone();
        let watch_written = written.clone();
        let watch_lock = input_lock.clone();
        let watch_started = reply_started.clone();
        let task = tokio::spawn(async move {
            watcher
                .watch(&watch_app, queue, |bytes| {
                    let written = watch_written.clone();
                    let lock = watch_lock.clone();
                    let started = watch_started.clone();
                    async move {
                        started.notify_one();
                        let _guard = lock.lock().await;
                        written.send(bytes).unwrap();
                    }
                })
                .await;
        });

        let mut notices = client.subscribe();
        tx.send(Effect::ClipboardRead(
            client.id,
            ClipboardLocation::Standard,
        ))
        .unwrap();
        let TerminalNotice::ClipboardRead { id: first } = notices.recv().await.unwrap().value
        else {
            panic!("expected first clipboard read notice");
        };

        // Hold the session input lock while a second read arrives to simulate
        // contention between watch's unprompted write and an auto-replying client.
        let held = input_lock.lock().await;
        tx.send(Effect::ClipboardRead(client.id, ClipboardLocation::Primary))
            .unwrap();
        reply_started.notified().await;

        assert!(
            effects
                .clipboard_reply(client.id, first, Some("late"))
                .is_empty()
        );
        assert!(matches!(
            notices.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        let auto_effects = effects.clone();
        let auto_written = written.clone();
        let auto_lock = input_lock.clone();
        let client_id = client.id;
        let auto_client = tokio::spawn(async move {
            let TerminalNotice::ClipboardRead { id: second } = notices.recv().await.unwrap().value
            else {
                panic!("expected replacement clipboard read notice");
            };
            let _guard = auto_lock.lock().await;
            let bytes = auto_effects.clipboard_reply(client_id, second, Some("secret"));
            assert!(!bytes.is_empty());
            auto_written.send(bytes).unwrap();
        });

        drop(held);
        auto_client.await.unwrap();

        assert_eq!(replies.recv_async().await.unwrap(), EMPTY);
        assert_eq!(
            replies.recv_async().await.unwrap(),
            b"\x1b]52;p;c2VjcmV0\x1b\\"
        );

        drop(tx);
        task.await.unwrap();
        assert!(replies.is_empty());
    }

    #[tokio::test]
    async fn detaching_while_superseding_a_read_still_replies_to_both_in_order() {
        let (_directory, _, app) = super::super::tests::app();
        let effects = Effects::default();
        let client = effects.launch_attachment(None);
        let (tx, queue) = flume::unbounded();
        let (written, replies) = flume::unbounded();
        let input_lock = Arc::new(tokio::sync::Mutex::new(()));
        let reply_started = Arc::new(Notify::new());

        let watcher = effects.clone();
        let watch_app = app.clone();
        let watch_written = written.clone();
        let watch_lock = input_lock.clone();
        let watch_started = reply_started.clone();
        let task = tokio::spawn(async move {
            watcher
                .watch(&watch_app, queue, |bytes| {
                    let written = watch_written.clone();
                    let lock = watch_lock.clone();
                    let started = watch_started.clone();
                    async move {
                        started.notify_one();
                        let _guard = lock.lock().await;
                        written.send(bytes).unwrap();
                    }
                })
                .await;
        });

        let mut notices = client.subscribe();
        tx.send(Effect::ClipboardRead(
            client.id,
            ClipboardLocation::Standard,
        ))
        .unwrap();
        let TerminalNotice::ClipboardRead { .. } = notices.recv().await.unwrap().value else {
            panic!("expected first clipboard read notice");
        };

        let held = input_lock.lock().await;
        tx.send(Effect::ClipboardRead(client.id, ClipboardLocation::Primary))
            .unwrap();
        reply_started.notified().await;
        drop(client);
        drop(held);

        assert_eq!(replies.recv_async().await.unwrap(), EMPTY);
        assert_eq!(replies.recv_async().await.unwrap(), b"\x1b]52;p;\x1b\\");
        assert!(matches!(
            notices.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        drop(tx);
        task.await.unwrap();
        assert!(replies.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_effect_loop_writes_one_reply_on_expiry_and_on_detach() {
        let (_directory, _, app) = super::super::tests::app();
        for detach in [false, true] {
            let effects = Effects::default();
            let client = effects.launch_attachment(None);
            let (tx, queue) = flume::unbounded();
            let (written, replies) = flume::unbounded();
            let watcher = effects.clone();
            let app = app.clone();
            let task = tokio::spawn(async move {
                watcher
                    .watch(&app, queue, |bytes| {
                        let written = written.clone();
                        async move { written.send(bytes).unwrap() }
                    })
                    .await;
            });
            let mut notices = client.subscribe();
            tx.send(Effect::ClipboardRead(
                client.id,
                ClipboardLocation::Standard,
            ))
            .unwrap();
            let TerminalNotice::ClipboardRead { id } = notices.recv().await.unwrap().value else {
                panic!("expected a clipboard read notice");
            };
            if detach {
                let detached = Instant::now();
                drop(client);
                assert_eq!(replies.recv_async().await.unwrap(), EMPTY);
                assert!(detached.elapsed() < CLIPBOARD_ANSWER_TIME);
            } else {
                tokio::time::advance(CLIPBOARD_ANSWER_TIME - Duration::from_millis(1)).await;
                tokio::task::yield_now().await;
                assert!(replies.is_empty());
                tokio::time::advance(Duration::from_millis(1)).await;
                assert_eq!(replies.recv_async().await.unwrap(), EMPTY);
                assert!(effects.clipboard_reply(client.id, id, Some("x")).is_empty());
            }
            drop(tx);
            task.await.unwrap();
            assert!(replies.is_empty());
        }
    }
}
