//! Host terminal effects and delivery to the device operating the PTY.
use crate::{server::App, terminal_protocol::TerminalNotice};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_pty::{ClipboardLocation, PromptEvent, TerminalEffect, TerminalHooks};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

const LONG_COMMAND: Duration = Duration::from_secs(10);
const CLIPBOARD_ANSWER_TIME: Duration = Duration::from_secs(30);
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
    active: AtomicU64,
    phones: Mutex<BTreeSet<String>>,
    metadata: Mutex<Metadata>,
    read: Mutex<Option<ReadRequest>>,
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
    when: Instant,
}

pub(super) enum Effect {
    Terminal(TerminalEffect),
    ClipboardWrite(String),
    ClipboardRead(ClipboardLocation),
}

pub(super) fn hooks() -> (TerminalHooks, flume::Receiver<Effect>) {
    let (tx, queue) = flume::bounded(128);
    let events = tx.clone();
    let writes = tx.clone();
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
                writes.try_send(Effect::ClipboardWrite(text)).is_ok()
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
                {
                    let _ = tx.try_send(Effect::ClipboardRead(request.location));
                }
                None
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
            active: AtomicU64::new(0),
            phones: Mutex::default(),
            metadata: Mutex::default(),
            read: Mutex::default(),
        }))
    }
}

pub(super) struct Attachment {
    effects: Effects,
    pub(super) id: u64,
}

impl Attachment {
    pub(super) fn activate(&self) {
        self.effects.0.active.store(self.id, Ordering::Relaxed);
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.effects.0.notices.subscribe()
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let _ = self.effects.0.active.compare_exchange(
            self.id,
            0,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        let mut read = self.effects.0.read.lock().unwrap();
        if read.as_ref().is_some_and(|read| read.recipient == self.id) {
            *read = None;
        }
    }
}

impl Effects {
    pub(super) fn attach(&self, device: Option<&str>) -> Attachment {
        if let Some(device) = device {
            self.0.phones.lock().unwrap().insert(device.to_owned());
        }
        let attachment = Attachment {
            effects: self.clone(),
            id: self.0.next_id.fetch_add(1, Ordering::Relaxed),
        };
        attachment.activate();
        attachment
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

    pub(super) async fn watch(&self, app: &App, queue: flume::Receiver<Effect>) {
        let mut command = None;
        let mut noticed = false;
        while let Ok(effect) = queue.recv_async().await {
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
                    if command
                        .take()
                        .is_some_and(|start| start.elapsed() >= LONG_COMMAND)
                        && !noticed
                    {
                        self.push(app, exit_code.is_some_and(|code| code != 0));
                    }
                }
                Effect::Terminal(TerminalEffect::Prompt(_)) => {}
                Effect::ClipboardWrite(text) => {
                    let recipient = self.0.active.load(Ordering::Relaxed);
                    if recipient != 0 {
                        self.notify(Some(recipient), TerminalNotice::ClipboardWrite { text });
                    }
                }
                Effect::ClipboardRead(location) => {
                    let recipient = self.0.active.load(Ordering::Relaxed);
                    if recipient != 0 && self.0.notices.receiver_count() != 0 {
                        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
                        *self.0.read.lock().unwrap() = Some(ReadRequest {
                            id,
                            recipient,
                            location,
                            when: Instant::now(),
                        });
                        self.notify(Some(recipient), TerminalNotice::ClipboardRead { id });
                    }
                }
            }
        }
    }

    pub(super) fn clipboard_reply(&self, recipient: u64, id: u64, text: Option<&str>) -> Vec<u8> {
        let mut pending = self.0.read.lock().unwrap();
        let Some(read) = pending.as_ref().filter(|read| {
            read.recipient == recipient
                && read.id == id
                && read.when.elapsed() < CLIPBOARD_ANSWER_TIME
        }) else {
            return Vec::new();
        };
        let location = match read.location {
            ClipboardLocation::Standard => 'c',
            ClipboardLocation::Selection => 's',
            ClipboardLocation::Primary => 'p',
        };
        *pending = None;
        let Some(text) = text.filter(|text| text.len() <= MAX_CLIPBOARD_BYTES) else {
            return Vec::new();
        };
        format!("\x1b]52;{location};{}\x1b\\", STANDARD.encode(text)).into_bytes()
    }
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
