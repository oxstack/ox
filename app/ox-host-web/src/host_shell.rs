//! Shells a linked OX host opens here under its command grant.
//!
//! The grant (`WorkerGrant::may_run_commands`) works like a saved SSH key:
//! once the operator of this host has turned it on for a link, agents on the
//! linked host open interactive shells here and drive them with no further
//! prompt. Each shell is a PTY running the host user's login shell, the same
//! process a paired device's terminal runs. The linked host reaches it only
//! through `/api/host-shell`, one signed request per call, and every call
//! checks the grant again. Turning the grant off or revoking the link ends
//! the link's shells. Every open, input and close is appended to
//! [`LOG`] in the host's state directory.
use crate::{
    server::{App, Proof, paired_identity},
    state::State,
};
use axum::{
    Json,
    extract::State as Extract,
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The record of what linked hosts ran here, in the host's state directory.
pub const LOG: &str = "host-commands.log";
/// The record is rotated to `host-commands.log.1` past this size.
const LOG_ROTATE_BYTES: u64 = 4 * 1024 * 1024;
/// How much of one input the record keeps.
const LOG_INPUT_CHARS: usize = 4096;

/// Open shells one link may hold at once by default. The caps keep a
/// runaway agent from filling this host with shells. Set
/// [`SHELLS_PER_LINK_ENV`] on the host to change it; `0` removes the cap.
pub const SHELLS_PER_LINK: usize = 4;
/// Open shells this host holds for all links together by default. Set
/// [`SHELLS_PER_HOST_ENV`] on the host to change it; `0` removes the cap.
pub const SHELLS_PER_HOST: usize = 16;
/// The host's environment variable for the per-link shell cap.
pub const SHELLS_PER_LINK_ENV: &str = "OX_HOST_SHELLS_PER_LINK";
/// The host's environment variable for the per-host shell cap.
pub const SHELLS_PER_HOST_ENV: &str = "OX_HOST_SHELLS_PER_HOST";

/// The shell caps in force; `None` is no cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Caps {
    per_link: Option<usize>,
    per_host: Option<usize>,
}

/// A cap a setting gives: the default when unset or unreadable, none for `0`.
fn cap_from(setting: Option<&str>, default: usize) -> Option<usize> {
    match setting.map(str::trim).filter(|s| !s.is_empty()) {
        None => Some(default),
        Some(text) => match text.parse::<usize>() {
            Ok(0) => None,
            Ok(cap) => Some(cap),
            Err(_) => Some(default),
        },
    }
}

fn caps() -> Caps {
    let read = |name: &str, default| cap_from(std::env::var(name).ok().as_deref(), default);
    Caps {
        per_link: read(SHELLS_PER_LINK_ENV, SHELLS_PER_LINK),
        per_host: read(SHELLS_PER_HOST_ENV, SHELLS_PER_HOST),
    }
}

impl Caps {
    /// Why one more shell cannot open, given the shells this link and this
    /// host already hold.
    fn refuse(self, link_open: usize, host_open: usize) -> Option<String> {
        if let Some(cap) = self.per_link.filter(|&cap| link_open >= cap) {
            return Some(format!(
                "This link already has {cap} shells open here, the most this host allows ({SHELLS_PER_LINK_ENV}). Close one first."
            ));
        }
        if let Some(cap) = self.per_host.filter(|&cap| host_open >= cap) {
            return Some(format!(
                "This host already has {cap} linked shells open, the most it allows ({SHELLS_PER_HOST_ENV}). Try again later."
            ));
        }
        None
    }
}
/// A shell with no call and no output for this long is closed, so a shell an
/// agent forgot does not hold one of the link's places forever. Set
/// [`IDLE_MINUTES_ENV`] on the host to change it; `0` never closes one.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The host's environment variable for the idle timeout, in minutes.
pub const IDLE_MINUTES_ENV: &str = "OX_HOST_SHELL_IDLE_MINUTES";

/// The idle timeout a setting gives: the default when unset or unreadable,
/// none for `0`.
fn idle_timeout_from(setting: Option<&str>) -> Option<Duration> {
    match setting.map(str::trim).filter(|s| !s.is_empty()) {
        None => Some(IDLE_TIMEOUT),
        Some(text) => match text.parse::<u64>() {
            Ok(0) => None,
            Ok(minutes) => Some(Duration::from_secs(minutes.saturating_mul(60))),
            Err(_) => Some(IDLE_TIMEOUT),
        },
    }
}

fn idle_timeout() -> Option<Duration> {
    idle_timeout_from(std::env::var(IDLE_MINUTES_ENV).ok().as_deref())
}
/// The largest input one `send` writes to the shell.
pub const MAX_INPUT_BYTES: usize = 32 * 1024;
/// The longest a `send` or `read` waits for output.
pub const MAX_WAIT_MS: u64 = 20_000;
/// Output kept per shell until it is read. Older output is dropped first and
/// counted in `dropped`.
pub const OUTPUT_BUFFER_BYTES: usize = 1024 * 1024;
/// The most output one read returns; `more` says whether output is left.
pub const MAX_READ_BYTES: usize = 64 * 1024;
/// A read that waits returns once output has been quiet this long.
const QUIET: Duration = Duration::from_millis(300);
/// The size of the terminal a shell runs in: rows, columns.
pub const SIZE: (u16, u16) = (40, 160);

/// One call on `/api/host-shell`. The linked host signs its JSON text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Call {
    /// Start a shell. `cwd` must be an absolute directory; the default is the
    /// host user's home directory.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Write `input` to the shell as typed (send `\n` to run a line, `\u0003`
    /// for Ctrl-C), then read like [`Call::Read`].
    Send {
        shell: String,
        input: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u64>,
    },
    /// Return output since the last read. With `wait_ms`, wait up to that
    /// long for output and until it has been quiet briefly. With `screen`,
    /// also return the visible terminal screen as text, for full-screen
    /// programs.
    Read {
        shell: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        screen: bool,
    },
    /// End the shell and every process it started.
    Close { shell: String },
    /// The shells this link has open here.
    List,
}

/// The limits the receiving host applies, reported on `open` and `list`.
pub fn limits() -> Value {
    let caps = caps();
    json!({
        "shells_per_link": caps.per_link,
        "shells_per_host": caps.per_host,
        "idle_timeout_seconds": idle_timeout().map(|t| t.as_secs()),
        "max_input_bytes": MAX_INPUT_BYTES,
        "max_wait_ms": MAX_WAIT_MS,
        "output_buffer_bytes": OUTPUT_BUFFER_BYTES,
        "max_read_bytes": MAX_READ_BYTES,
        "rows": SIZE.0,
        "columns": SIZE.1,
    })
}

/// Output kept for one shell: terminal escape sequences removed, the rest
/// kept as written, up to [`OUTPUT_BUFFER_BYTES`].
#[derive(Default)]
struct Output {
    text: VecDeque<u8>,
    dropped: u64,
    /// Bumps on every chunk, so a waiting read sees new output.
    chunks: u64,
    /// When the shell last wrote anything.
    last: Option<Instant>,
    strip: Strip,
}

/// How many bytes at the end of `text[..end]` start a UTF-8 character whose
/// remaining bytes are not there yet.
fn incomplete_tail(text: &VecDeque<u8>, end: usize) -> usize {
    for back in 1..=end.min(3) {
        let byte = text[end - back];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        let needs = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if needs > back { back } else { 0 };
    }
    0
}

impl Output {
    fn push_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.strip.feed(byte, &mut self.text);
        }
        if self.text.len() > OUTPUT_BUFFER_BYTES {
            let excess = self.text.len() - OUTPUT_BUFFER_BYTES;
            self.text.drain(..excess);
            self.dropped += excess as u64;
        }
        self.chunks = self.chunks.wrapping_add(1);
        self.last = Some(Instant::now());
    }

    /// Take up to [`MAX_READ_BYTES`] of output, ending on a character
    /// boundary; the bytes dropped since the last take; and whether output
    /// is left. The start of a character whose other bytes have not arrived
    /// stays for the next take, unless `flush` says no more output will come.
    fn take(&mut self, flush: bool) -> (String, u64, bool) {
        let mut end = self.text.len().min(MAX_READ_BYTES);
        if !(flush && end == self.text.len()) {
            end -= incomplete_tail(&self.text, end);
        }
        let bytes: Vec<u8> = self.text.drain(..end).collect();
        let dropped = std::mem::take(&mut self.dropped);
        (
            String::from_utf8_lossy(&bytes).into_owned(),
            dropped,
            self.text.len() > incomplete_tail(&self.text, self.text.len()),
        )
    }
}

/// Removes terminal control sequences from a byte stream, one byte at a time,
/// so a sequence split across reads is still removed whole. Keeps newlines
/// and tabs. A carriage return before a newline is dropped; any other one
/// redraws the line, which becomes a new line here.
#[derive(Default)]
enum Strip {
    #[default]
    Text,
    CarriageReturn,
    Escape,
    /// `ESC [`: parameters until a final byte.
    Csi,
    /// `ESC ]`, `ESC P`, `ESC X`, `ESC ^`, `ESC _`: a string until BEL or `ESC \`.
    String,
    StringEscape,
    /// `ESC` and an intermediate byte: one more byte ends it.
    Charset,
}

impl Strip {
    fn feed(&mut self, byte: u8, out: &mut VecDeque<u8>) {
        match self {
            Self::Text | Self::CarriageReturn => {
                if matches!(self, Self::CarriageReturn) && byte != b'\n' && byte != b'\r' {
                    out.push_back(b'\n');
                }
                *self = Self::Text;
                match byte {
                    0x1b => *self = Self::Escape,
                    b'\r' => *self = Self::CarriageReturn,
                    b'\n' | b'\t' => out.push_back(byte),
                    0x00..=0x1f | 0x7f => {}
                    _ => out.push_back(byte),
                }
            }
            Self::Escape => {
                *self = match byte {
                    b'[' => Self::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => Self::String,
                    0x20..=0x2f => Self::Charset,
                    _ => Self::Text,
                };
            }
            Self::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    *self = Self::Text;
                }
            }
            Self::String => match byte {
                0x07 => *self = Self::Text,
                0x1b => *self = Self::StringEscape,
                _ => {}
            },
            Self::StringEscape => {
                *self = if byte == b'\\' {
                    Self::Text
                } else {
                    Self::String
                };
            }
            Self::Charset => *self = Self::Text,
        }
    }
}

struct Shell {
    /// The link on this host that opened it.
    device: String,
    source: String,
    cwd: PathBuf,
    program: String,
    opened_at: i64,
    /// The running terminal. [`Shell::end`] takes it, which ends the shell
    /// and every process it started whoever else still holds this `Shell`.
    pty: Mutex<Option<Arc<ox_pty::Terminal>>>,
    ended: tokio::sync::watch::Sender<bool>,
    screen: Arc<Mutex<ox_pty::Screen>>,
    output: Arc<Mutex<Output>>,
    last_call: Mutex<Instant>,
}

impl Shell {
    fn touch(&self) {
        *self.last_call.lock().unwrap() = Instant::now();
    }
    /// Time since the last call or the last output, whichever is newer.
    fn idle(&self) -> Duration {
        let called = self.last_call.lock().unwrap().elapsed();
        match self.output.lock().unwrap().last {
            Some(wrote) => called.min(wrote.elapsed()),
            None => called,
        }
    }
    /// End the shell now. A call still waiting on it returns at once.
    fn end(&self) {
        self.pty.lock().unwrap().take();
        self.ended.send_replace(true);
    }
    fn closed(&self) -> bool {
        *self.ended.borrow()
    }
    /// `None` while the shell runs; its exit code, if any, once it ended.
    fn ended(&self) -> Option<Option<i32>> {
        self.screen
            .lock()
            .unwrap()
            .outcome
            .as_ref()
            .map(|outcome| outcome.clone().ok().flatten())
    }
}

/// The shells open on this host, by ID, and the links of shells being opened.
#[derive(Clone, Default)]
pub(crate) struct Registry(
    Arc<Mutex<HashMap<String, Arc<Shell>>>>,
    Arc<Mutex<Vec<String>>>,
);

/// A place held for a shell that is starting, so opens that run at the same
/// time cannot all pass the cap check. Dropping it gives the place back.
#[derive(Debug)]
struct Place {
    opening: Arc<Mutex<Vec<String>>>,
    link: String,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut opening = self.opening.lock().unwrap();
        if let Some(at) = opening.iter().position(|link| link == &self.link) {
            opening.swap_remove(at);
        }
    }
}

impl Registry {
    /// Hold a place for one more shell of `link`, or say why none is left.
    /// The check and the reservation happen under one lock.
    fn reserve(&self, link: &str, caps: Caps) -> Result<Place, String> {
        let shells = self.0.lock().unwrap();
        let mut opening = self.1.lock().unwrap();
        let link_open = shells.values().filter(|s| s.device == link).count()
            + opening.iter().filter(|l| l.as_str() == link).count();
        if let Some(refusal) = caps.refuse(link_open, shells.len() + opening.len()) {
            return Err(refusal);
        }
        opening.push(link.to_owned());
        Ok(Place {
            opening: Arc::clone(&self.1),
            link: link.to_owned(),
        })
    }

    /// Put the started shell in the place held for it.
    fn fill(&self, place: Place, id: String, shell: Arc<Shell>) {
        let mut shells = self.0.lock().unwrap();
        shells.insert(id, shell);
        drop(place);
    }

    /// End every shell whose link no longer holds the command grant, and
    /// every shell idle past [`IDLE_TIMEOUT`].
    pub(crate) fn end_denied(&self, state: &Mutex<State>) {
        let idle = idle_timeout();
        let ended: Vec<(String, Arc<Shell>, &'static str)> = {
            let state = state.lock().unwrap();
            let mut shells = self.0.lock().unwrap();
            let mut ended = Vec::new();
            shells.retain(|id, shell| {
                let reason = if !state.may_run_commands(&shell.device, Some(&shell.source)) {
                    "grant withdrawn"
                } else if idle.is_some_and(|limit| shell.idle() >= limit) {
                    "idle timeout"
                } else {
                    return true;
                };
                ended.push((id.clone(), shell.clone(), reason));
                false
            });
            ended
        };
        if ended.is_empty() {
            return;
        }
        let dir = state.lock().unwrap().dir().to_owned();
        for (_, shell, _) in &ended {
            shell.end();
        }
        for (id, shell, reason) in ended {
            let _ = record(
                &dir,
                json!({"event":"close","shell":id,"link":shell.device,"source":shell.source,"reason":reason}),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// Keep ending shells whose grant went away, on every change of the host's
/// state and at least every 30 seconds for idle shells and expired links.
pub(crate) fn watch(app: App) {
    let mut changed = app.state.lock().unwrap().changed.subscribe();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                result = changed.changed() => if result.is_err() { return },
                _ = tokio::time::sleep(Duration::from_secs(30)) => {},
            }
            app.shells.end_denied(&app.state);
        }
    });
}

/// Append one entry to the record of what linked hosts ran here.
fn record(dir: &Path, mut entry: Value) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    entry["at"] = crate::devices::now().into();
    let path = dir.join(LOG);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        std::fs::rename(&path, dir.join(format!("{LOG}.1")))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)?;
    let mut line = serde_json::to_vec(&entry)?;
    line.push(b'\n');
    file.write_all(&line)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    proof: Proof,
    request: String,
}

fn failure(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message})))
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

/// `/api/host-shell`: one signed call from a linked host.
pub(crate) async fn handle(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Json(body): Json<Envelope>,
) -> Reply {
    let deny = || {
        failure(
            StatusCode::FORBIDDEN,
            "This host does not let this link run commands. Its operator can turn on Allow commands for the linking host under Settings → Hosts, or run ox host commands <device> on there.",
        )
    };
    let id = paired_identity(&app, &headers).map_err(|_| deny())?;
    let call: Call = serde_json::from_str(&body.request)
        .map_err(|_| failure(StatusCode::BAD_REQUEST, "Unknown shell request."))?;
    let (source, label, dir) = {
        let mut state = app.state.lock().unwrap();
        if !state.prove_worker(&id, &body.proof.nonce, &body.proof.signature, &body.request)
            || !state.may_run_commands(&id, None)
        {
            return Err(deny());
        }
        let grant = state.worker_grant(&id).cloned().ok_or_else(deny)?;
        (
            grant.source,
            state.device_label(&id).unwrap_or_default(),
            state.dir().to_owned(),
        )
    };
    let unrecorded = |_| {
        failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "This host could not record the command, so it did not run it.",
        )
    };
    match call {
        Call::Open { cwd } => {
            let cwd = match cwd {
                Some(cwd) => {
                    let path = PathBuf::from(&cwd);
                    if !path.is_absolute() || !path.is_dir() {
                        return Err(failure(
                            StatusCode::BAD_REQUEST,
                            "Give cwd as an absolute directory that exists on this host.",
                        ));
                    }
                    path
                }
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| PathBuf::from("/")),
            };
            let place = app
                .shells
                .reserve(&id, caps())
                .map_err(|refusal| failure(StatusCode::TOO_MANY_REQUESTS, &refusal))?;
            let shell = crate::state::random();
            record(
                &dir,
                json!({"event":"open","shell":shell,"link":id,"label":label,"source":source,"cwd":cwd}),
            )
            .map_err(unrecorded)?;
            let output = Arc::new(Mutex::new(Output::default()));
            let tap = Arc::clone(&output);
            let command = ox_pty::TerminalCommand::shell();
            let program = command.program.display().to_string();
            let check_app = app.clone();
            let (check_id, check_source) = (id.clone(), source.clone());
            let check: ox_pty::Check = Box::new(move || {
                check_app
                    .state
                    .lock()
                    .unwrap()
                    .may_run_commands(&check_id, Some(&check_source))
                    .then_some(())
                    .ok_or_else(|| "Commands were turned off for this link.".into())
            });
            let (pty, screen, _updates) = ox_pty::Terminal::start_with_options(
                cwd.clone(),
                command,
                check,
                SIZE,
                ox_pty::TerminalOptions {
                    interactive_shell: true,
                    output: Some(Box::new(move |bytes| tap.lock().unwrap().push_bytes(bytes))),
                    ..Default::default()
                },
            )
            .map_err(|_| {
                failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "This host could not start a shell.",
                )
            })?;
            app.shells.fill(
                place,
                shell.clone(),
                Arc::new(Shell {
                    device: id,
                    source,
                    cwd: cwd.clone(),
                    program: program.clone(),
                    opened_at: crate::devices::now(),
                    pty: Mutex::new(Some(Arc::new(pty))),
                    ended: tokio::sync::watch::Sender::new(false),
                    screen,
                    output,
                    last_call: Mutex::new(Instant::now()),
                }),
            );
            Ok(Json(
                json!({"shell":shell,"cwd":cwd,"program":program,"limits":limits()}),
            ))
        }
        Call::Send {
            shell,
            input,
            wait_ms,
        } => {
            let open = find(&app, &id, &shell)?;
            if input.len() > MAX_INPUT_BYTES {
                return Err(failure(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Send at most 32 KiB of input at once.",
                ));
            }
            let kept: String = input.chars().take(LOG_INPUT_CHARS).collect();
            record(
                &dir,
                json!({"event":"input","shell":shell,"link":open.device,"source":open.source,
                    "input":kept,"bytes":input.len(),"truncated":kept.len() < input.len()}),
            )
            .map_err(unrecorded)?;
            let gone = || failure(StatusCode::GONE, "This shell has ended.");
            if open.ended().is_some() {
                return Err(gone());
            }
            let pty = open.pty.lock().unwrap().clone().ok_or_else(gone)?;
            let mut ended = open.ended.subscribe();
            // Give the terminal up as soon as the shell is ended, so a full
            // input queue cannot keep a withdrawn shell alive.
            let sent = tokio::select! {
                sent = pty.send_input_async(input.into_bytes()) => sent,
                _ = ended.wait_for(|ended| *ended) => false,
            };
            drop(pty);
            if !sent {
                return Err(gone());
            }
            Ok(Json(read(&open, &shell, wait_ms, false, true).await))
        }
        Call::Read {
            shell,
            wait_ms,
            screen,
        } => {
            let open = find(&app, &id, &shell)?;
            Ok(Json(read(&open, &shell, wait_ms, screen, false).await))
        }
        Call::Close { shell } => {
            let open = find(&app, &id, &shell)?;
            app.shells.0.lock().unwrap().remove(&shell);
            open.end();
            record(
                &dir,
                json!({"event":"close","shell":shell,"link":open.device,"source":open.source,"reason":"closed by the linked host"}),
            )
            .map_err(unrecorded)?;
            Ok(Json(json!({"shell":shell,"closed":true})))
        }
        Call::List => {
            let shells = app.shells.0.lock().unwrap();
            let mut rows: Vec<_> = shells
                .iter()
                .filter(|(_, s)| s.device == id)
                .map(|(shell, s)| {
                    json!({"shell":shell,"cwd":s.cwd,"program":s.program,"opened_at":s.opened_at,
                        "idle_seconds":s.idle().as_secs(),"running":s.ended().is_none() && !s.closed()})
                })
                .collect();
            rows.sort_by_key(|row| row["opened_at"].as_i64());
            Ok(Json(json!({"shells":rows,"limits":limits()})))
        }
    }
}

fn find(app: &App, id: &str, shell: &str) -> Result<Arc<Shell>, (StatusCode, Json<Value>)> {
    let open = app
        .shells
        .0
        .lock()
        .unwrap()
        .get(shell)
        .filter(|s| s.device == id)
        .cloned()
        .ok_or_else(|| {
            failure(
                StatusCode::NOT_FOUND,
                "No such shell on this host. It may have been closed or timed out; open another.",
            )
        })?;
    open.touch();
    Ok(open)
}

/// Read a shell's output. `after_input` is a read that follows a `send`: it
/// waits for output the input causes, so output left unread before it does
/// not end the wait.
async fn read(
    shell: &Shell,
    id: &str,
    wait_ms: Option<u64>,
    screen: bool,
    after_input: bool,
) -> Value {
    let wait = Duration::from_millis(wait_ms.unwrap_or(0).min(MAX_WAIT_MS));
    if !wait.is_zero() {
        let deadline = Instant::now() + wait;
        // Output already waiting counts: a read returns it once the shell has
        // been quiet, instead of waiting out `wait_ms` for more.
        let (start, buffered, last) = {
            let output = shell.output.lock().unwrap();
            (
                output.chunks,
                !after_input && !output.text.is_empty(),
                output.last,
            )
        };
        let mut seen = start;
        let mut quiet_since = last.filter(|_| buffered).unwrap_or_else(Instant::now);
        loop {
            if Instant::now() >= deadline || shell.ended().is_some() || shell.closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let now = shell.output.lock().unwrap().chunks;
            if now != seen {
                seen = now;
                quiet_since = Instant::now();
            } else if (seen != start || buffered) && quiet_since.elapsed() >= QUIET {
                break;
            }
        }
    }
    let ended = shell.ended();
    let over = ended.is_some() || shell.closed();
    let (output, dropped, more) = shell.output.lock().unwrap().take(over);
    let mut reply = json!({"shell":id,"output":output,"more":more,"running":!over});
    if dropped > 0 {
        reply["dropped_bytes"] = dropped.into();
    }
    if let Some(code) = ended.flatten() {
        reply["exit_code"] = code.into();
    }
    if screen && let Ok(grid) = shell.screen.lock().unwrap().grid() {
        reply["screen"] = grid.contents().into();
    }
    reply
}

/// Run one shell call on the linked host `selector` names (its ID or its
/// saved name) from this host's saved links in `registry`.
pub fn call(registry: &Path, selector: &str, call: &Call) -> io::Result<Value> {
    let links = crate::paired_hosts::worker_links(registry)?;
    let wanted = selector.trim();
    let host = links
        .iter()
        .find(|h| h.id.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            let mut named = links.iter().filter(|h| h.name.eq_ignore_ascii_case(wanted));
            match (named.next(), named.next()) {
                (Some(host), None) => Some(host),
                _ => None,
            }
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "No linked host named {wanted:?}. See list_ox_hosts. To set one up: on the other host, open Settings → Remote access, choose Another OX host with Run commands on, and create the invitation (or run ox host pair --commands). Then link it on this host under Settings → Hosts."
                ),
            )
        })?
        .clone();
    crate::server::background_keychain().map_err(io::Error::other)?;
    let request = serde_json::to_string(call)?;
    let rt = crate::client::runtime()?;
    rt.block_on(async { host.client()?.host_shell(&request, &host.name).await })
}

#[cfg(test)]
mod tests;
