//! Generic spec-compliant JSON-RPC 2.0 over newline-delimited stdio ACP driver.
//!
//! Supports dedicated per-session ACP child processes (`AcpTransport`) as well
//! as optional reference-counted process multiplexing (`SharedAcpProcess`) when
//! `AcpProcessSpec::shared_process` is enabled for sessions sharing identical
//! normalized launch parameters `(program, args, env, cwd)`.
use crate::runtime::RequestId;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ffi::OsStr,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

#[path = "../../../../src/acp_profile_spec.rs"]
mod profile_spec;
pub use profile_spec::{
    AcpProfile, MAX_ARG_LEN, MAX_ARGS, MAX_COMMAND_LEN, MAX_ENV_KEY_LEN, MAX_ENV_VALUE_LEN,
    MAX_ENV_VARS, MAX_LABEL_LEN, MAX_PROFILE_NAME_LEN, validate_profile_name,
};

pub const STDERR_LINES: usize = 12;
pub const STDERR_LINE_CHARS: usize = 512;
const STDERR_LINE_LIMIT: u64 = 16 * 1024;
const FRAME_LIMIT: u64 = 64 * 1024 * 1024;
const RETAIN_BUFFER_MAX: usize = 256 * 1024;
const RETAIN_BUFFER_TARGET: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Reply {
        id: i64,
        result: Result<Value, String>,
    },
    Update(Value),
    Permission {
        id: RequestId,
        params: Value,
    },
    Closed(String),
}

/// Optional synchronous hook invoked when `session/request_permission` arrives.
/// Returning `Some(result)` answers the request immediately on the wire;
/// returning `None` forwards [`Event::Permission`] to the session listener.
pub type PermissionHook = Arc<dyn Fn(&RequestId, &Value) -> Option<Value> + Send + Sync>;

/// Resolve an executable strictly from absolute entries in `path` (or validate
/// an absolute executable `command`) before changing working directories so a
/// repository checkout can never supply an executable via relative `PATH`.
pub fn resolve_executable(command: &str, path: &OsStr) -> Option<PathBuf> {
    let candidate = Path::new(command);
    if candidate.is_absolute() {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    if command.is_empty() || command.contains('/') || command.contains('\\') {
        return None;
    }
    std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(command))
        .find(|p| is_executable_file(p))
}

fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Strip OX host IPC/control variables, relay/gateway secrets, and OX-managed
/// provider credentials so sign-in tokens and API keys never leak into an ACP
/// subprocess.
pub fn strip_managed_env(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|name| name.starts_with("OX_HOST_"))
        {
            command.env_remove(key);
        }
    }
    for key in MANAGED_SECRET_ENV_KEYS {
        command.env_remove(key);
    }
}

const MANAGED_SECRET_ENV_KEYS: &[&str] = &[
    "OX_HOST_LIFETIME_SOCKET",
    "OX_HOST_HELPER_TOKEN",
    "OX_HOST_PARENT_LEASE",
    "OX_HOST_STOCK_ENV",
    "OX_HOST_WORKER_ROUTE",
    "OX_HOST_WORKER_PARENT",
    "OX_WORKER_SESSION",
    "OX_MEMORY_MAX_SENSITIVITY",
    "CODEOX_TOKEN",
    "OX_GATEWAY_KEY",
    "BRAVE_API_KEY",
    "BRAVE_SEARCH_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_AWS_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN",
    "OPENROUTER_API_KEY",
    "OPENCODE_API_KEY",
];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AcpProcessKey {
    program: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    env_remove: BTreeSet<String>,
    strip_ox_managed_env: bool,
    cwd: Option<PathBuf>,
    agent_name: String,
}

#[derive(Clone)]
pub struct AcpProcessSpec {
    pub agent_name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub strip_ox_managed_env: bool,
    pub cwd: Option<PathBuf>,
    pub shared_process: bool,
    pub permission_hook: Option<PermissionHook>,
}

impl AcpProcessSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            agent_name: "ACP".into(),
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            strip_ox_managed_env: true,
            cwd: None,
            shared_process: false,
            permission_hook: None,
        }
    }

    pub fn normalized_key(&self) -> AcpProcessKey {
        let program = self
            .program
            .canonicalize()
            .unwrap_or_else(|_| self.program.clone());
        let cwd = self
            .cwd
            .as_ref()
            .map(|dir| dir.canonicalize().unwrap_or_else(|_| dir.clone()));
        let mut env_remove: BTreeSet<String> = self.env_remove.iter().cloned().collect();
        if self.strip_ox_managed_env {
            for key in MANAGED_SECRET_ENV_KEYS {
                env_remove.insert((*key).to_owned());
            }
        }
        let env: BTreeMap<String, String> = self
            .env
            .iter()
            .filter(|(k, _)| !env_remove.contains(*k) || k.as_str() == "PATH")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        AcpProcessKey {
            program,
            args: self.args.clone(),
            env,
            env_remove,
            strip_ox_managed_env: self.strip_ox_managed_env,
            cwd,
            agent_name: self.agent_name.clone(),
        }
    }

    pub fn to_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        if self.strip_ox_managed_env {
            strip_managed_env(&mut command);
        }
        for key in &self.env_remove {
            command.env_remove(key);
        }
        for (key, value) in &self.env {
            // Respect explicit removals except for `PATH`, which callers set deliberately.
            if key == "PATH" || !command.get_envs().any(|(k, _)| k == key.as_str()) {
                command.env(key, value);
            }
        }
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        command
    }
}

impl AcpProfile {
    /// Validate and resolve a trusted user `[acp.<name>]` profile into a launchable [`AcpProcessSpec`].
    pub fn to_process_spec(
        &self,
        name: &str,
        path: &OsStr,
        cwd: &Path,
        extra_strip: &[String],
    ) -> io::Result<AcpProcessSpec> {
        self.validate(name)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
        let program = resolve_executable(&self.command, path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "ACP profile {name:?} executable {:?} was not found on PATH",
                    self.command
                ),
            )
        })?;
        let mut env = self.env.clone();
        if let Some(path_str) = path.to_str() {
            env.insert("PATH".into(), path_str.to_owned());
        }
        Ok(AcpProcessSpec {
            agent_name: self.display_label(name).to_owned(),
            program,
            args: self.args.clone(),
            env,
            env_remove: extra_strip.to_vec(),
            strip_ox_managed_env: true,
            cwd: Some(cwd.to_path_buf()),
            shared_process: self.shared_process,
            permission_hook: None,
        })
    }
}

enum Outgoing {
    Frame(Value),
    CloseStdin,
}

enum Closing {
    OutputClosed,
    Failed(String),
    Dropped,
}

/// Low-level JSON-RPC 2.0 stdio transport owning one ACP child process group.
pub struct AcpTransport {
    agent_name: Arc<str>,
    writes: mpsc::Sender<Outgoing>,
    close: mpsc::Sender<Closing>,
}

impl AcpTransport {
    pub fn from_spec(
        spec: &AcpProcessSpec,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let cmd = spec.to_command();
        Self::from_command(
            spec.agent_name.clone(),
            cmd,
            spec.permission_hook.clone(),
            deliver,
        )
    }

    pub fn from_command(
        agent_name: impl Into<Arc<str>>,
        mut command: Command,
        permission_hook: Option<PermissionHook>,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let agent_name: Arc<str> = agent_name.into();
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut input = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (writes, messages) = mpsc::channel::<Outgoing>();
        let (close, closing) = mpsc::channel();
        let deliver = Arc::new(deliver);

        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(STDERR_LINES)));
        let stderr_capture = Arc::clone(&stderr_tail);
        let (stderr_done_tx, stderr_done_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut raw = Vec::new();
            while read_bounded_stderr_line(&mut reader, &mut raw) {
                let text = String::from_utf8_lossy(&raw);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let bounded: String = trimmed.chars().take(STDERR_LINE_CHARS).collect();
                let mut tail = stderr_capture.lock().unwrap_or_else(|e| e.into_inner());
                if tail.len() == STDERR_LINES {
                    tail.pop_front();
                }
                tail.push_back(bounded);
            }
            let _ = stderr_done_tx.send(());
        });

        let output_event = deliver.clone();
        let read_close = close.clone();
        let response_writer = writes.clone();
        let read_agent = Arc::clone(&agent_name);
        thread::spawn(move || {
            let result = read_messages(
                &read_agent,
                &mut output,
                &response_writer,
                permission_hook.as_ref(),
                output_event.as_ref(),
            );
            let reason = result.map_or_else(
                |e| Closing::Failed(e.to_string()),
                |()| Closing::OutputClosed,
            );
            let _ = read_close.send(reason);
        });

        let write_close = close.clone();
        let write_agent = Arc::clone(&agent_name);
        thread::spawn(move || {
            while let Ok(Outgoing::Frame(value)) = messages.recv() {
                if let Err(e) = write_message(&mut input, &value) {
                    let _ = write_close
                        .send(Closing::Failed(format!("{write_agent} input closed: {e}")));
                    break;
                }
            }
        });

        let close_agent = Arc::clone(&agent_name);
        thread::spawn(move || {
            let ended = loop {
                match closing.recv_timeout(Duration::from_secs(2)) {
                    Ok(ended) => break ended,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break Closing::Dropped,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if super::child_exited_unreaped(child.id()) {
                            break Closing::OutputClosed;
                        }
                    }
                }
            };
            let group = -(child.id() as i32);
            let grace = Duration::from_millis(250);
            if matches!(ended, Closing::Dropped) {
                // ACP agents can finalize their session when stdin closes.
                thread::sleep(grace);
            }
            // Keep the direct child unreaped through both signals, so the process group ID
            // cannot be recycled while tools and other children are being shut down.
            unsafe { libc::kill(group, libc::SIGTERM) };
            thread::sleep(grace);
            unsafe { libc::kill(group, libc::SIGKILL) };
            let status = child.wait();
            let _ = stderr_done_rx.recv_timeout(grace);
            let diagnostics: Vec<String> = stderr_tail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            let mut reason = match ended {
                Closing::Dropped => return,
                Closing::Failed(reason) => reason,
                Closing::OutputClosed => match status {
                    Ok(status) if status.success() => {
                        format!("{close_agent} closed its output")
                    }
                    Ok(status) => format!("{close_agent} closed its output ({status})"),
                    Err(e) => format!("{close_agent} closed its output: {e}"),
                },
            };
            if !diagnostics.is_empty() {
                reason.push('\n');
                reason.push_str(&diagnostics.join("\n"));
            }
            deliver(Event::Closed(reason));
        });

        Ok(Self {
            agent_name,
            writes,
            close,
        })
    }

    pub fn request(&self, id: i64, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.agent_name,
            &self.writes,
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
        )
    }

    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.agent_name,
            &self.writes,
            json!({"jsonrpc":"2.0", "method":method, "params":params}),
        )
    }

    pub fn reply(&self, id: &RequestId, result: Value) -> io::Result<()> {
        send(
            &self.agent_name,
            &self.writes,
            json!({"jsonrpc":"2.0", "id":id, "result":result}),
        )
    }

    pub fn unsupported(&self, id: &RequestId) -> io::Result<()> {
        send(&self.agent_name, &self.writes, method_not_found(json!(id)))
    }
}

impl Drop for AcpTransport {
    fn drop(&mut self) {
        let _ = self.close.send(Closing::Dropped);
        let _ = self.writes.send(Outgoing::CloseStdin);
    }
}

struct Subscriber {
    deliver: Arc<dyn Fn(Event) + Send + Sync>,
    permission_hook: Option<PermissionHook>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionOwnership {
    Pending {
        subscriber_id: u64,
        wire_id: i64,
        op_generation: u64,
    },
    Active {
        subscriber_id: u64,
        op_generation: u64,
    },
    Retiring {
        subscriber_id: u64,
        op_generation: u64,
    },
}

impl SessionOwnership {
    fn subscriber_id(self) -> u64 {
        match self {
            Self::Pending { subscriber_id, .. }
            | Self::Active { subscriber_id, .. }
            | Self::Retiring { subscriber_id, .. } => subscriber_id,
        }
    }

    fn op_generation(self) -> u64 {
        match self {
            Self::Pending { op_generation, .. }
            | Self::Active { op_generation, .. }
            | Self::Retiring { op_generation, .. } => op_generation,
        }
    }
}

struct InFlightRequest {
    subscriber_id: u64,
    caller_id: i64,
    op_generation: u64,
    pending_session_id: Option<String>,
    binds_session_from_result: bool,
    fork_source_session_id: Option<String>,
    target_session_id: Option<String>,
    prompt_key: Option<(String, u64, u64)>,
}

enum InitState {
    Unstarted,
    InFlight {
        wire_id: i64,
        waiters: Vec<(u64, i64)>,
    },
    Ready(Value),
}

struct SharedInner {
    transport: Option<AcpTransport>,
    next_wire_id: i64,
    next_op_generation: u64,
    init: InitState,
    subscribers: HashMap<u64, Subscriber>,
    in_flight: HashMap<i64, InFlightRequest>,
    session_owners: HashMap<String, SessionOwnership>,
    active_prompts: HashMap<(String, u64, u64), usize>,
    permission_owners: HashMap<RequestId, (u64, u64)>,
    closed_reason: Option<String>,
}

impl SharedInner {
    fn has_outstanding_work(&self, sid: &str, subscriber_id: u64, op_generation: u64) -> bool {
        self.active_prompts
            .get(&(sid.to_owned(), subscriber_id, op_generation))
            .copied()
            .unwrap_or(0)
            > 0
            || self.in_flight.values().any(|req| {
                req.subscriber_id == subscriber_id
                    && req.op_generation == op_generation
                    && (req.target_session_id.as_deref() == Some(sid)
                        || req.pending_session_id.as_deref() == Some(sid))
            })
    }

    fn maybe_clear_retired_session(&mut self, sid: &str, subscriber_id: u64, op_generation: u64) {
        if self.session_owners.get(sid)
            == Some(&SessionOwnership::Retiring {
                subscriber_id,
                op_generation,
            })
            && !self.has_outstanding_work(sid, subscriber_id, op_generation)
        {
            self.session_owners.remove(sid);
        }
    }
}

/// Reference-counted multiplexed ACP child process shared across concurrent
/// [`AcpSession`] handles with identical [`AcpProcessKey`] parameters.
pub struct SharedAcpProcess {
    key: AcpProcessKey,
    pool: Weak<Mutex<HashMap<AcpProcessKey, Arc<SharedAcpProcess>>>>,
    agent_name: Arc<str>,
    inner: Mutex<SharedInner>,
}

#[derive(Clone, Default)]
pub struct SharedAcpPool {
    entries: Arc<Mutex<HashMap<AcpProcessKey, Arc<SharedAcpProcess>>>>,
}

impl SharedAcpPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<SharedAcpPool> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    pub fn active_process_count(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn acquire(
        &self,
        spec: &AcpProcessSpec,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<AcpSession> {
        static SUBSCRIBER_SEQ: AtomicU64 = AtomicU64::new(1);
        let subscriber_id = SUBSCRIBER_SEQ.fetch_add(1, Ordering::Relaxed);
        let key = spec.normalized_key();
        let subscriber = Subscriber {
            deliver: Arc::new(deliver),
            permission_hook: spec.permission_hook.clone(),
        };

        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key).cloned() {
            let mut inner = existing.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed_reason.is_none() && inner.transport.is_some() {
                inner.subscribers.insert(subscriber_id, subscriber);
                drop(inner);
                return Ok(AcpSession {
                    inner: SessionInner::Shared {
                        process: existing,
                        subscriber_id,
                    },
                });
            }
            map.remove(&key);
        }

        let shared = Arc::new(SharedAcpProcess {
            key: key.clone(),
            pool: Arc::downgrade(&self.entries),
            agent_name: Arc::from(spec.agent_name.as_str()),
            inner: Mutex::new(SharedInner {
                transport: None,
                next_wire_id: 1,
                next_op_generation: 1,
                init: InitState::Unstarted,
                subscribers: HashMap::from([(subscriber_id, subscriber)]),
                in_flight: HashMap::new(),
                session_owners: HashMap::new(),
                active_prompts: HashMap::new(),
                permission_owners: HashMap::new(),
                closed_reason: None,
            }),
        });
        let weak_proc = Arc::downgrade(&shared);
        // Multiplexed transport routes permission events per session rather than
        // using a single process-wide permission hook.
        let mut transport_spec = spec.clone();
        transport_spec.permission_hook = None;
        let transport = AcpTransport::from_spec(&transport_spec, move |event| {
            if let Some(proc) = weak_proc.upgrade() {
                proc.handle_transport_event(event);
            }
        })?;
        {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reason) = inner.closed_reason.clone() {
                return Err(io::Error::other(reason));
            }
            inner.transport = Some(transport);
        }
        map.insert(key, Arc::clone(&shared));
        Ok(AcpSession {
            inner: SessionInner::Shared {
                process: shared,
                subscriber_id,
            },
        })
    }
}

impl SharedAcpProcess {
    pub fn session_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribers
            .len()
    }

    fn handle_transport_event(self: &Arc<Self>, event: Event) {
        type EventCallback = Arc<dyn Fn(Event) + Send + Sync>;
        type PendingDelivery = (EventCallback, i64, Result<Value, String>);

        match event {
            Event::Reply {
                id: wire_id,
                mut result,
            } => {
                let deliveries: Vec<PendingDelivery> = {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let InitState::InFlight {
                        wire_id: init_wire, ..
                    } = &inner.init
                        && *init_wire == wire_id
                    {
                        let InitState::InFlight { waiters, .. } = std::mem::replace(
                            &mut inner.init,
                            match &result {
                                Ok(val) => InitState::Ready(val.clone()),
                                Err(_) => InitState::Unstarted,
                            },
                        ) else {
                            unreachable!()
                        };
                        waiters
                            .into_iter()
                            .filter_map(|(sub_id, caller_id)| {
                                inner.subscribers.get(&sub_id).map(|sub| {
                                    (Arc::clone(&sub.deliver), caller_id, result.clone())
                                })
                            })
                            .collect()
                    } else if let Some(req) = inner.in_flight.remove(&wire_id) {
                        if let Some(ref key) = req.prompt_key
                            && let Some(count) = inner.active_prompts.get_mut(key)
                        {
                            *count = count.saturating_sub(1);
                            if *count == 0 {
                                inner.active_prompts.remove(key);
                            }
                        }
                        match &result {
                            Err(_) => {
                                if let Some(ref pending_sid) = req.pending_session_id
                                    && inner.session_owners.get(pending_sid)
                                        == Some(&SessionOwnership::Pending {
                                            subscriber_id: req.subscriber_id,
                                            wire_id,
                                            op_generation: req.op_generation,
                                        })
                                {
                                    inner.session_owners.remove(pending_sid);
                                }
                            }
                            Ok(val) if req.binds_session_from_result => {
                                let resolved_sid = val
                                    .get("sessionId")
                                    .and_then(Value::as_str)
                                    .filter(|s| {
                                        !s.trim().is_empty() && !s.chars().any(char::is_control)
                                    })
                                    .map(str::to_owned)
                                    .or_else(|| req.pending_session_id.clone());
                                if let Some(ref pending_sid) = req.pending_session_id
                                    && resolved_sid.as_deref() != Some(pending_sid.as_str())
                                    && inner.session_owners.get(pending_sid)
                                        == Some(&SessionOwnership::Pending {
                                            subscriber_id: req.subscriber_id,
                                            wire_id,
                                            op_generation: req.op_generation,
                                        })
                                {
                                    inner.session_owners.remove(pending_sid);
                                }
                                match resolved_sid {
                                    None => {
                                        result = Err(
                                            "ACP session response did not include a valid sessionId"
                                                .into(),
                                        );
                                    }
                                    Some(sid)
                                        if req.fork_source_session_id.as_deref()
                                            == Some(sid.as_str()) =>
                                    {
                                        result = Err(
                                            "ACP session/fork returned the source sessionId instead of a new forked sessionId"
                                                .into(),
                                        );
                                    }
                                    Some(sid) => {
                                        if inner.subscribers.contains_key(&req.subscriber_id) {
                                            match inner.session_owners.get(&sid).copied() {
                                                None => {
                                                    inner.session_owners.insert(
                                                        sid,
                                                        SessionOwnership::Active {
                                                            subscriber_id: req.subscriber_id,
                                                            op_generation: req.op_generation,
                                                        },
                                                    );
                                                }
                                                Some(SessionOwnership::Pending {
                                                    subscriber_id,
                                                    wire_id: w,
                                                    ..
                                                }) if subscriber_id == req.subscriber_id
                                                    && w == wire_id =>
                                                {
                                                    inner.session_owners.insert(
                                                        sid,
                                                        SessionOwnership::Active {
                                                            subscriber_id: req.subscriber_id,
                                                            op_generation: req.op_generation,
                                                        },
                                                    );
                                                }
                                                Some(SessionOwnership::Active {
                                                    subscriber_id,
                                                    ..
                                                }) if subscriber_id == req.subscriber_id
                                                    && req.fork_source_session_id.is_none() => {}
                                                Some(_) => {
                                                    result = Err(
                                                        "ACP sessionId is already owned or retiring on another multiplexed session"
                                                            .into(),
                                                    );
                                                }
                                            }
                                        } else if inner.session_owners.get(&sid)
                                            == Some(&SessionOwnership::Pending {
                                                subscriber_id: req.subscriber_id,
                                                wire_id,
                                                op_generation: req.op_generation,
                                            })
                                        {
                                            inner.session_owners.remove(&sid);
                                        }
                                    }
                                }
                            }
                            Ok(_) => {}
                        }
                        if let Some(ref sid) = req.target_session_id {
                            inner.maybe_clear_retired_session(
                                sid,
                                req.subscriber_id,
                                req.op_generation,
                            );
                        }
                        if let Some(ref sid) = req.pending_session_id {
                            inner.maybe_clear_retired_session(
                                sid,
                                req.subscriber_id,
                                req.op_generation,
                            );
                        }
                        inner
                            .subscribers
                            .get(&req.subscriber_id)
                            .map(|sub| (Arc::clone(&sub.deliver), req.caller_id, result))
                            .into_iter()
                            .collect()
                    } else {
                        Vec::new()
                    }
                };
                for (deliver, caller_id, res) in deliveries {
                    deliver(Event::Reply {
                        id: caller_id,
                        result: res,
                    });
                }
            }
            Event::Update(params) => {
                let target = {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .and_then(|sid| match inner.session_owners.get(sid).copied() {
                            Some(
                                SessionOwnership::Pending { subscriber_id, .. }
                                | SessionOwnership::Active { subscriber_id, .. },
                            ) => inner.subscribers.get(&subscriber_id),
                            Some(SessionOwnership::Retiring { .. }) | None => None,
                        })
                        .map(|sub| Arc::clone(&sub.deliver))
                };
                if let Some(deliver) = target {
                    deliver(Event::Update(params));
                }
            }
            Event::Permission { id, params } => {
                enum Phase1 {
                    RunHook {
                        sid: String,
                        subscriber_id: u64,
                        op_generation: u64,
                        hook: PermissionHook,
                        deliver: Arc<dyn Fn(Event) + Send + Sync>,
                    },
                    Deliver(Arc<dyn Fn(Event) + Send + Sync>),
                    CancelOrphan,
                }
                let phase1 = {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let active_owner =
                        params
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .and_then(|sid| match inner.session_owners.get(sid).copied() {
                                Some(
                                    SessionOwnership::Pending {
                                        subscriber_id,
                                        op_generation,
                                        ..
                                    }
                                    | SessionOwnership::Active {
                                        subscriber_id,
                                        op_generation,
                                    },
                                ) => Some((sid.to_owned(), subscriber_id, op_generation)),
                                Some(SessionOwnership::Retiring { .. }) | None => None,
                            });
                    match active_owner.and_then(|(sid, sub_id, op_gen)| {
                        inner.subscribers.get(&sub_id).map(|s| {
                            (
                                sid,
                                sub_id,
                                op_gen,
                                Arc::clone(&s.deliver),
                                s.permission_hook.clone(),
                            )
                        })
                    }) {
                        Some((sid, subscriber_id, op_generation, deliver, Some(hook))) => {
                            Phase1::RunHook {
                                sid,
                                subscriber_id,
                                op_generation,
                                hook,
                                deliver,
                            }
                        }
                        Some((_sid, subscriber_id, op_generation, deliver, None)) => {
                            inner
                                .permission_owners
                                .insert(id.clone(), (subscriber_id, op_generation));
                            Phase1::Deliver(deliver)
                        }
                        None => Phase1::CancelOrphan,
                    }
                };
                match phase1 {
                    Phase1::RunHook {
                        sid,
                        subscriber_id,
                        op_generation,
                        hook,
                        deliver,
                    } => {
                        // Execute external permission hook WITHOUT holding `self.inner`, so
                        // re-entrant calls on `AcpSession` (e.g. `session_cancel`) never deadlock!
                        let decision = hook(&id, &params);
                        let forward = {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            let still_owned = inner.closed_reason.is_none()
                                && inner.subscribers.contains_key(&subscriber_id)
                                && matches!(
                                    inner.session_owners.get(&sid).copied(),
                                    Some(
                                        SessionOwnership::Pending {
                                            subscriber_id: s,
                                            op_generation: g,
                                            ..
                                        }
                                        | SessionOwnership::Active {
                                            subscriber_id: s,
                                            op_generation: g,
                                        }
                                    ) if s == subscriber_id && g == op_generation
                                );
                            if !still_owned {
                                if let Some(transport) = &inner.transport {
                                    let _ = transport
                                        .reply(&id, json!({"outcome":{"outcome":"cancelled"}}));
                                }
                                None
                            } else if let Some(reply) = decision {
                                if let Some(transport) = &inner.transport {
                                    let _ = transport.reply(&id, reply);
                                }
                                None
                            } else {
                                inner
                                    .permission_owners
                                    .insert(id.clone(), (subscriber_id, op_generation));
                                Some(deliver)
                            }
                        };
                        if let Some(deliver) = forward {
                            deliver(Event::Permission { id, params });
                        }
                    }
                    Phase1::Deliver(deliver) => deliver(Event::Permission { id, params }),
                    Phase1::CancelOrphan => {
                        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(transport) = &inner.transport {
                            let _ =
                                transport.reply(&id, json!({"outcome":{"outcome":"cancelled"}}));
                        }
                    }
                }
            }
            Event::Closed(reason) => {
                if let Some(pool) = self.pool.upgrade() {
                    let mut map = pool.lock().unwrap_or_else(|e| e.into_inner());
                    if map
                        .get(&self.key)
                        .is_some_and(|current| Arc::as_ptr(current) == Arc::as_ptr(self))
                    {
                        map.remove(&self.key);
                    }
                }
                let callbacks: Vec<_> = {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.closed_reason = Some(reason.clone());
                    inner
                        .subscribers
                        .values()
                        .map(|s| Arc::clone(&s.deliver))
                        .collect()
                };
                for deliver in callbacks {
                    deliver(Event::Closed(reason.clone()));
                }
            }
        }
    }

    fn send_request(
        &self,
        subscriber_id: u64,
        caller_id: i64,
        method: &str,
        params: Value,
    ) -> io::Result<()> {
        let immediate_init = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reason) = &inner.closed_reason {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, reason.clone()));
            }
            if !inner.subscribers.contains_key(&subscriber_id) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("{} session closed", self.agent_name),
                ));
            }
            if method == "initialize" {
                let deliver = Arc::clone(&inner.subscribers[&subscriber_id].deliver);
                match &mut inner.init {
                    InitState::Ready(cached) => Some((deliver, cached.clone())),
                    InitState::InFlight { waiters, .. } => {
                        waiters.push((subscriber_id, caller_id));
                        return Ok(());
                    }
                    InitState::Unstarted => {
                        let wire_id = inner.next_wire_id;
                        inner.next_wire_id += 1;
                        let Some(transport) = inner.transport.as_ref() else {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("{} writer closed", self.agent_name),
                            ));
                        };
                        transport.request(wire_id, method, params)?;
                        inner.init = InitState::InFlight {
                            wire_id,
                            waiters: vec![(subscriber_id, caller_id)],
                        };
                        return Ok(());
                    }
                }
            } else {
                let maybe_sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match method {
                    "session/new" => {
                        let op_generation = inner.next_op_generation;
                        inner.next_op_generation += 1;
                        let wire_id = inner.next_wire_id;
                        inner.next_wire_id += 1;
                        let Some(transport) = inner.transport.as_ref() else {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("{} writer closed", self.agent_name),
                            ));
                        };
                        transport.request(wire_id, method, params)?;
                        inner.in_flight.insert(
                            wire_id,
                            InFlightRequest {
                                subscriber_id,
                                caller_id,
                                op_generation,
                                pending_session_id: None,
                                binds_session_from_result: true,
                                fork_source_session_id: None,
                                target_session_id: None,
                                prompt_key: None,
                            },
                        );
                        return Ok(());
                    }
                    "session/fork" => {
                        let Some(source_sid) = maybe_sid else {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "session/fork requires a sessionId",
                            ));
                        };
                        // Forking spawns a new subscriber for the fork while the original
                        // subscriber keeps owning `source_sid`. Never touch ownership of
                        // `source_sid`; bind only the newly returned forked sessionId, and
                        // refuse only if `source_sid` is mid-open or retiring.
                        if matches!(
                            inner.session_owners.get(&source_sid),
                            Some(
                                SessionOwnership::Pending { .. }
                                    | SessionOwnership::Retiring { .. }
                            )
                        ) {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "ACP source sessionId is still opening or retiring",
                            ));
                        }
                        let op_generation = inner.next_op_generation;
                        inner.next_op_generation += 1;
                        let wire_id = inner.next_wire_id;
                        inner.next_wire_id += 1;
                        let Some(transport) = inner.transport.as_ref() else {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("{} writer closed", self.agent_name),
                            ));
                        };
                        transport.request(wire_id, method, params)?;
                        inner.in_flight.insert(
                            wire_id,
                            InFlightRequest {
                                subscriber_id,
                                caller_id,
                                op_generation,
                                pending_session_id: None,
                                binds_session_from_result: true,
                                fork_source_session_id: Some(source_sid),
                                target_session_id: None,
                                prompt_key: None,
                            },
                        );
                        return Ok(());
                    }
                    "session/load" | "session/resume" => {
                        let Some(sid) = maybe_sid else {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("{method} requires a sessionId"),
                            ));
                        };
                        let (op_generation, pending_claim) = match inner
                            .session_owners
                            .get(&sid)
                            .copied()
                        {
                            None => {
                                let op_gen = inner.next_op_generation;
                                inner.next_op_generation += 1;
                                (op_gen, true)
                            }
                            Some(SessionOwnership::Active {
                                subscriber_id: owner,
                                op_generation,
                            }) if owner == subscriber_id => (op_generation, false),
                            Some(_) => {
                                return Err(io::Error::new(
                                    io::ErrorKind::PermissionDenied,
                                    "ACP sessionId belongs to or is retiring on another multiplexed session",
                                ));
                            }
                        };
                        let wire_id = inner.next_wire_id;
                        inner.next_wire_id += 1;
                        let Some(transport) = inner.transport.as_ref() else {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("{} writer closed", self.agent_name),
                            ));
                        };
                        transport.request(wire_id, method, params)?;
                        if pending_claim {
                            inner.session_owners.insert(
                                sid.clone(),
                                SessionOwnership::Pending {
                                    subscriber_id,
                                    wire_id,
                                    op_generation,
                                },
                            );
                        }
                        inner.in_flight.insert(
                            wire_id,
                            InFlightRequest {
                                subscriber_id,
                                caller_id,
                                op_generation,
                                pending_session_id: pending_claim.then(|| sid.clone()),
                                binds_session_from_result: pending_claim,
                                fork_source_session_id: None,
                                target_session_id: Some(sid),
                                prompt_key: None,
                            },
                        );
                        return Ok(());
                    }
                    _ => {
                        let op_generation = if let Some(ref sid) = maybe_sid {
                            match inner.session_owners.get(sid).copied() {
                                Some(SessionOwnership::Active {
                                    subscriber_id: owner,
                                    op_generation,
                                }) if owner == subscriber_id => op_generation,
                                _ => {
                                    return Err(io::Error::new(
                                        io::ErrorKind::PermissionDenied,
                                        "ACP sessionId belongs to another multiplexed session or is not active",
                                    ));
                                }
                            }
                        } else {
                            let op_gen = inner.next_op_generation;
                            inner.next_op_generation += 1;
                            op_gen
                        };
                        let wire_id = inner.next_wire_id;
                        inner.next_wire_id += 1;
                        let Some(transport) = inner.transport.as_ref() else {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("{} writer closed", self.agent_name),
                            ));
                        };
                        transport.request(wire_id, method, params)?;
                        let prompt_key = if method == "session/prompt" {
                            maybe_sid.as_ref().map(|sid| {
                                let key = (sid.clone(), subscriber_id, op_generation);
                                *inner.active_prompts.entry(key.clone()).or_default() += 1;
                                key
                            })
                        } else {
                            None
                        };
                        inner.in_flight.insert(
                            wire_id,
                            InFlightRequest {
                                subscriber_id,
                                caller_id,
                                op_generation,
                                pending_session_id: None,
                                binds_session_from_result: false,
                                fork_source_session_id: None,
                                target_session_id: maybe_sid,
                                prompt_key,
                            },
                        );
                        return Ok(());
                    }
                }
            }
        };
        if let Some((deliver, cached)) = immediate_init {
            deliver(Event::Reply {
                id: caller_id,
                result: Ok(cached),
            });
        }
        Ok(())
    }

    fn send_notify(&self, subscriber_id: u64, method: &str, params: Value) -> io::Result<()> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reason) = &inner.closed_reason {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, reason.clone()));
        }
        if !inner.subscribers.contains_key(&subscriber_id) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{} session closed", self.agent_name),
            ));
        }
        if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
            match inner.session_owners.get(sid).copied() {
                Some(
                    SessionOwnership::Pending {
                        subscriber_id: owner,
                        ..
                    }
                    | SessionOwnership::Active {
                        subscriber_id: owner,
                        ..
                    },
                ) if owner == subscriber_id => {}
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "ACP sessionId belongs to another multiplexed session or is not active",
                    ));
                }
            }
        }
        let Some(transport) = inner.transport.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{} writer closed", self.agent_name),
            ));
        };
        transport.notify(method, params)
    }

    fn send_reply(&self, subscriber_id: u64, id: &RequestId, result: Value) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.permission_owners.get(id).copied() {
            Some((owner, _)) if owner == subscriber_id => {
                inner.permission_owners.remove(id);
            }
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Permission request belongs to another multiplexed ACP session",
                ));
            }
            None => {}
        }
        let Some(transport) = inner.transport.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{} writer closed", self.agent_name),
            ));
        };
        transport.reply(id, result)
    }

    fn send_unsupported(&self, subscriber_id: u64, id: &RequestId) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(owner, _)) = inner.permission_owners.get(id)
            && owner != subscriber_id
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Request belongs to another multiplexed ACP session",
            ));
        }
        inner.permission_owners.remove(id);
        let Some(transport) = inner.transport.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{} writer closed", self.agent_name),
            ));
        };
        transport.unsupported(id)
    }

    fn detach_subscriber(&self, subscriber_id: u64) {
        // Lock the pool first whenever present so no concurrent `acquire` can
        // attach to a process whose last subscriber is shutting it down.
        let pool_arc = self.pool.upgrade();
        let mut pool_guard = pool_arc
            .as_ref()
            .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.subscribers.remove(&subscriber_id);
        if let InitState::InFlight { waiters, .. } = &mut inner.init {
            waiters.retain(|(sub, _)| *sub != subscriber_id);
        }
        let owned_sessions: Vec<(String, u64)> = inner
            .session_owners
            .iter()
            .filter(|&(_, ownership)| ownership.subscriber_id() == subscriber_id)
            .map(|(sid, ownership)| (sid.clone(), ownership.op_generation()))
            .collect();
        let mut prompts_to_cancel = Vec::new();
        for (sid, op_generation) in owned_sessions {
            let has_prompts = inner
                .active_prompts
                .get(&(sid.clone(), subscriber_id, op_generation))
                .copied()
                .unwrap_or(0)
                > 0;
            if has_prompts {
                prompts_to_cancel.push(sid.clone());
            }
            if inner.has_outstanding_work(&sid, subscriber_id, op_generation) {
                inner.session_owners.insert(
                    sid,
                    SessionOwnership::Retiring {
                        subscriber_id,
                        op_generation,
                    },
                );
            } else {
                inner.session_owners.remove(&sid);
            }
        }
        let orphan_permissions: Vec<RequestId> = inner
            .permission_owners
            .iter()
            .filter(|&(_, &(owner, _))| owner == subscriber_id)
            .map(|(id, _)| id.clone())
            .collect();
        for pid in &orphan_permissions {
            inner.permission_owners.remove(pid);
        }

        if inner.subscribers.is_empty() {
            if let Some(ref mut map) = pool_guard
                && map
                    .get(&self.key)
                    .is_some_and(|entry| std::ptr::eq(Arc::as_ptr(entry), self))
            {
                map.remove(&self.key);
            }
            // Dropping `transport` closes stdin and tears down the child process group.
            let dropped_transport = inner.transport.take();
            drop(inner);
            drop(pool_guard);
            drop(dropped_transport);
            return;
        }

        // Other sessions remain active on this shared ACP process: cancel any
        // unanswered permissions or in-flight prompts belonging to the retiring session.
        if let Some(transport) = inner.transport.as_ref() {
            for pid in orphan_permissions {
                let _ = transport.reply(&pid, json!({"outcome":{"outcome":"cancelled"}}));
            }
            for sid in prompts_to_cancel {
                let _ = transport.notify("session/cancel", json!({"sessionId": sid}));
            }
        }
    }
}

enum SessionInner {
    Dedicated(AcpTransport),
    Shared {
        process: Arc<SharedAcpProcess>,
        subscriber_id: u64,
    },
}

/// High-level ACP session handle over either a dedicated [`AcpTransport`] or a
/// reference-counted [`SharedAcpProcess`].
pub struct AcpSession {
    inner: SessionInner,
}

impl AcpSession {
    pub fn spawn(
        spec: &AcpProcessSpec,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::spawn_in_pool(SharedAcpPool::global(), spec, deliver)
    }

    pub fn spawn_in_pool(
        pool: &SharedAcpPool,
        spec: &AcpProcessSpec,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if spec.shared_process {
            pool.acquire(spec, deliver)
        } else {
            Ok(Self {
                inner: SessionInner::Dedicated(AcpTransport::from_spec(spec, deliver)?),
            })
        }
    }

    pub fn from_command(
        agent_name: impl Into<Arc<str>>,
        command: Command,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Ok(Self {
            inner: SessionInner::Dedicated(AcpTransport::from_command(
                agent_name, command, None, deliver,
            )?),
        })
    }

    pub fn is_shared(&self) -> bool {
        matches!(self.inner, SessionInner::Shared { .. })
    }

    pub fn initialize(&self, id: i64, params: Value) -> io::Result<()> {
        self.request(id, "initialize", params)
    }

    pub fn session_new(&self, id: i64, params: Value) -> io::Result<()> {
        self.request(id, "session/new", params)
    }

    pub fn session_load(&self, id: i64, params: Value) -> io::Result<()> {
        self.request(id, "session/load", params)
    }

    pub fn session_prompt(&self, id: i64, params: Value) -> io::Result<()> {
        self.request(id, "session/prompt", params)
    }

    pub fn session_cancel(&self, session_id: &str) -> io::Result<()> {
        self.notify("session/cancel", json!({"sessionId": session_id}))
    }

    pub fn request(&self, id: i64, method: &str, params: Value) -> io::Result<()> {
        match &self.inner {
            SessionInner::Dedicated(transport) => transport.request(id, method, params),
            SessionInner::Shared {
                process,
                subscriber_id,
            } => process.send_request(*subscriber_id, id, method, params),
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        match &self.inner {
            SessionInner::Dedicated(transport) => transport.notify(method, params),
            SessionInner::Shared {
                process,
                subscriber_id,
            } => process.send_notify(*subscriber_id, method, params),
        }
    }

    pub fn reply(&self, id: &RequestId, result: Value) -> io::Result<()> {
        match &self.inner {
            SessionInner::Dedicated(transport) => transport.reply(id, result),
            SessionInner::Shared {
                process,
                subscriber_id,
            } => process.send_reply(*subscriber_id, id, result),
        }
    }

    pub fn unsupported(&self, id: &RequestId) -> io::Result<()> {
        match &self.inner {
            SessionInner::Dedicated(transport) => transport.unsupported(id),
            SessionInner::Shared {
                process,
                subscriber_id,
            } => process.send_unsupported(*subscriber_id, id),
        }
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        if let SessionInner::Shared {
            process,
            subscriber_id,
        } = &self.inner
        {
            process.detach_subscriber(*subscriber_id);
        }
    }
}

fn send(agent_name: &str, writes: &mpsc::Sender<Outgoing>, value: Value) -> io::Result<()> {
    writes.send(Outgoing::Frame(value)).map_err(|_| {
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            format!("{agent_name} writer closed"),
        )
    })
}

fn write_message(mut writer: impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn method_not_found(id: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method not found"}})
}

fn read_messages(
    agent_name: &str,
    mut output: impl BufRead,
    writes: &mpsc::Sender<Outgoing>,
    permission_hook: Option<&PermissionHook>,
    deliver: impl Fn(Event),
) -> io::Result<()> {
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if bytes.capacity() > RETAIN_BUFFER_MAX {
            bytes.shrink_to(RETAIN_BUFFER_TARGET);
        }
        let count = output
            .by_ref()
            .take(FRAME_LIMIT + 1)
            .read_until(b'\n', &mut bytes)?;
        if count == 0 {
            return Ok(());
        }
        if count as u64 > FRAME_LIMIT {
            return Err(io::Error::other(format!(
                "{agent_name} output exceeded the ACP frame limit"
            )));
        }
        let message = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::other(format!("Invalid {agent_name} ACP JSON: {e}")))?;
        read_message(agent_name, message, writes, permission_hook, &deliver)?;
    }
}

fn read_message(
    agent_name: &str,
    mut message: Value,
    writes: &mpsc::Sender<Outgoing>,
    permission_hook: Option<&PermissionHook>,
    deliver: impl Fn(Event),
) -> io::Result<()> {
    let invalid = || io::Error::other(format!("Invalid {agent_name} ACP message"));
    let fields = message.as_object_mut().ok_or_else(invalid)?;
    if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid());
    }
    let id = fields.remove("id");
    if let Some(method) = fields.remove("method") {
        let params = fields.remove("params").unwrap_or(Value::Null);
        return match (method.as_str().ok_or_else(invalid)?, id) {
            ("session/update", None) => {
                deliver(Event::Update(params));
                Ok(())
            }
            ("session/request_permission", Some(id)) if !id.is_null() => {
                let id: RequestId = serde_json::from_value(id).map_err(|_| invalid())?;
                if let Some(hook) = permission_hook
                    && let Some(result) = hook(&id, &params)
                {
                    return send(
                        agent_name,
                        writes,
                        json!({"jsonrpc":"2.0", "id":id, "result":result}),
                    );
                }
                deliver(Event::Permission { id, params });
                Ok(())
            }
            // A null ID cannot identify a permission prompt in OX. Cancel it on the wire.
            ("session/request_permission", Some(id)) => send(
                agent_name,
                writes,
                json!({
                    "jsonrpc":"2.0", "id":id, "result":{"outcome":{"outcome":"cancelled"}}
                }),
            ),
            (_, Some(id)) => send(agent_name, writes, method_not_found(id)),
            (_, None) => Ok(()),
        };
    }

    let result = match (fields.remove("result"), fields.remove("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => {
            let code = error["code"].as_i64().ok_or_else(invalid)?;
            let message = error["message"].as_str().ok_or_else(invalid)?;
            Err(format!("{agent_name} ACP error {code}: {message}"))
        }
        _ => return Err(invalid()),
    };
    // All OX requests use integer IDs. Uncorrelated protocol errors use a null ID.
    let Some(id) = id.and_then(|v| v.as_i64()) else {
        return Err(io::Error::other(
            result.err().unwrap_or_else(|| invalid().to_string()),
        ));
    };
    deliver(Event::Reply { id, result });
    Ok(())
}

/// Read up to `STDERR_LINE_LIMIT` bytes of one stderr line, discarding any
/// trailing bytes of an overlong line so a single huge line cannot grow memory
/// and invalid UTF-8 never closes the stderr drain early.
pub(crate) fn read_bounded_stderr_line(stream: &mut impl BufRead, bytes: &mut Vec<u8>) -> bool {
    bytes.clear();
    let n = Read::by_ref(stream)
        .take(STDERR_LINE_LIMIT)
        .read_until(b'\n', bytes)
        .unwrap_or(0);
    if n == 0 {
        return false;
    }
    if n as u64 == STDERR_LINE_LIMIT && bytes.last() != Some(&b'\n') {
        let mut discard = Vec::new();
        loop {
            discard.clear();
            let skipped = Read::by_ref(stream)
                .take(STDERR_LINE_LIMIT)
                .read_until(b'\n', &mut discard)
                .unwrap_or(0);
            if skipped == 0 || discard.last() == Some(&b'\n') {
                break;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOCK_MULTIPLEX_ACP: &str = r#"
import json, os, sys
from pathlib import Path

pid_file = os.environ.get("MOCK_ACP_PID_FILE")
if pid_file:
    Path(pid_file).write_text(str(os.getpid()))

init_count = 0
next_session = 0
cancelled = set()

def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

for raw in sys.stdin:
    frame = json.loads(raw)
    assert frame.get("jsonrpc") == "2.0"
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        init_count += 1
        send(id=req_id, result={"protocolVersion": 1, "initCount": init_count, "pid": os.getpid()})
    elif method == "session/new":
        next_session += 1
        sid = f"sess-{next_session}"
        send(id=req_id, result={"sessionId": sid})
    elif method == "session/load":
        sid = params["sessionId"]
        send(method="session/update", params={"sessionId": sid, "chunk": "loaded"})
        send(id=req_id, result={"sessionId": sid})
    elif method == "session/cancel":
        cancelled.add(params["sessionId"])
    elif method == "session/prompt":
        sid = params["sessionId"]
        text = params["prompt"][0]["text"]
        if text == "ask-perm":
            perm_id = f"perm-{sid}"
            send(id=perm_id, method="session/request_permission", params={"sessionId": sid, "tool": "bash"})
            while True:
                reply = json.loads(sys.stdin.readline())
                if reply.get("method") == "session/cancel":
                    cancelled.add(reply["params"]["sessionId"])
                    continue
                if "id" not in reply:
                    continue
                break
            assert reply["id"] == perm_id
            outcome = reply["result"]["outcome"]
            send(method="session/update", params={"sessionId": sid, "chunk": f"perm:{outcome.get('optionId', outcome['outcome'])}"})
            send(id=req_id, result={"stopReason": "end_turn"})
        elif text == "wait-cancel":
            while sid not in cancelled:
                line = sys.stdin.readline()
                if not line:
                    sys.exit(0)
                inner = json.loads(line)
                if inner.get("method") == "session/cancel":
                    cancelled.add(inner["params"]["sessionId"])
            send(id=req_id, result={"stopReason": "cancelled"})
        else:
            send(method="session/update", params={"sessionId": sid, "chunk": f"echo:{text}"})
            send(id=req_id, result={"stopReason": "end_turn"})
"#;

    #[test]
    fn dedicated_acp_session_supports_init_new_load_prompt_cancel_hook_and_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("dedicated.pid");
        let mut spec = AcpProcessSpec::new("python3");
        spec.agent_name = "MockACP".into();
        spec.args = vec!["-u".into(), "-c".into(), MOCK_MULTIPLEX_ACP.into()];
        spec.env
            .insert("MOCK_ACP_PID_FILE".into(), pid_file.display().to_string());
        spec.permission_hook = Some(Arc::new(|_id, params| {
            (params["tool"] == "bash")
                .then(|| json!({"outcome":{"outcome":"selected","optionId":"hook-allow"}}))
        }));

        let (tx, rx) = mpsc::channel();
        let session = AcpSession::spawn(&spec, move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();
        assert!(!session.is_shared());
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();

        session
            .initialize(1, json!({"protocolVersion": 1}))
            .unwrap();
        let Event::Reply {
            id: 1,
            result: Ok(init),
        } = next()
        else {
            panic!("expected initialize reply");
        };
        assert_eq!(init["protocolVersion"], 1);
        let child_pid = init["pid"].as_i64().unwrap() as i32;

        session.session_new(2, json!({})).unwrap();
        let Event::Reply {
            id: 2,
            result: Ok(opened),
        } = next()
        else {
            panic!("expected session/new reply");
        };
        assert_eq!(opened["sessionId"], "sess-1");

        session
            .session_load(3, json!({"sessionId": "sess-1"}))
            .unwrap();
        assert_eq!(
            next(),
            Event::Update(json!({"sessionId": "sess-1", "chunk": "loaded"}))
        );
        assert!(matches!(
            next(),
            Event::Reply {
                id: 3,
                result: Ok(_)
            }
        ));

        // Permission hook auto-answers `session/request_permission`.
        session
            .session_prompt(
                4,
                json!({"sessionId": "sess-1", "prompt": [{"type": "text", "text": "ask-perm"}]}),
            )
            .unwrap();
        assert_eq!(
            next(),
            Event::Update(json!({"sessionId": "sess-1", "chunk": "perm:hook-allow"}))
        );
        assert_eq!(
            next(),
            Event::Reply {
                id: 4,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        // Cancellation stops an active prompt cleanly.
        session
            .session_prompt(
                5,
                json!({"sessionId": "sess-1", "prompt": [{"type": "text", "text": "wait-cancel"}]}),
            )
            .unwrap();
        session.session_cancel("sess-1").unwrap();
        assert_eq!(
            next(),
            Event::Reply {
                id: 5,
                result: Ok(json!({"stopReason": "cancelled"})),
            }
        );

        drop(session);
        // Process group must be torn down after drop.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while unsafe { libc::kill(child_pid, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "dedicated ACP child {child_pid} did not terminate on drop"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn shared_acp_process_multiplexes_two_concurrent_sessions_and_shuts_down_on_last_drop() {
        let dir = tempfile::tempdir().unwrap();
        let pool = SharedAcpPool::new();
        let mut spec = AcpProcessSpec::new("python3");
        spec.agent_name = "SharedMock".into();
        spec.args = vec!["-u".into(), "-c".into(), MOCK_MULTIPLEX_ACP.into()];
        spec.cwd = Some(dir.path().to_path_buf());
        spec.shared_process = true;

        let (tx1, rx1) = mpsc::channel();
        let (tx2, rx2) = mpsc::channel();
        let s1 = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx1.send(ev);
        })
        .unwrap();
        let s2 = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx2.send(ev);
        })
        .unwrap();
        assert!(s1.is_shared() && s2.is_shared());
        assert_eq!(pool.active_process_count(), 1);

        // Both sessions can reuse local request ID `1` without colliding on the shared wire!
        s1.initialize(1, json!({"protocolVersion": 1})).unwrap();
        s2.initialize(1, json!({"protocolVersion": 1})).unwrap();

        let Event::Reply {
            id: 1,
            result: Ok(init1),
        } = rx1.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected s1 init reply");
        };
        let Event::Reply {
            id: 1,
            result: Ok(init2),
        } = rx2.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected s2 init reply");
        };
        // Both sessions share the exact same OS child PID and single wire initialize.
        assert_eq!(init1["pid"], init2["pid"]);
        assert_eq!(init1["initCount"], 1);
        assert_eq!(init2["initCount"], 1);
        let shared_pid = init1["pid"].as_i64().unwrap() as i32;

        s1.session_new(10, json!({})).unwrap();
        s2.session_new(10, json!({})).unwrap();
        let Event::Reply {
            id: 10,
            result: Ok(open1),
        } = rx1.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected s1 session/new");
        };
        let Event::Reply {
            id: 10,
            result: Ok(open2),
        } = rx2.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected s2 session/new");
        };
        let sid1 = open1["sessionId"].as_str().unwrap().to_owned();
        let sid2 = open2["sessionId"].as_str().unwrap().to_owned();
        assert_ne!(sid1, sid2);

        // Cross-session isolation: s1 cannot send prompts for s2's sessionId.
        assert!(
            s1.session_prompt(
                99,
                json!({"sessionId": sid2, "prompt": [{"type": "text", "text": "intrude"}]}),
            )
            .is_err()
        );

        // Concurrent prompts route streaming updates and replies strictly to their owner.
        s1.session_prompt(
            20,
            json!({"sessionId": sid1, "prompt": [{"type": "text", "text": "alpha"}]}),
        )
        .unwrap();
        s2.session_prompt(
            20,
            json!({"sessionId": sid2, "prompt": [{"type": "text", "text": "beta"}]}),
        )
        .unwrap();

        assert_eq!(
            rx1.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": sid1, "chunk": "echo:alpha"}))
        );
        assert_eq!(
            rx1.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 20,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": sid2, "chunk": "echo:beta"}))
        );
        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 20,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        // Dropping s1 keeps the shared child process alive for s2!
        drop(s1);
        assert_eq!(pool.active_process_count(), 1);
        s2.session_prompt(
            21,
            json!({"sessionId": sid2, "prompt": [{"type": "text", "text": "still-alive"}]}),
        )
        .unwrap();
        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": sid2, "chunk": "echo:still-alive"}))
        );
        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 21,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        // Dropping the last session (s2) evicts the pool entry and terminates the child process.
        drop(s2);
        assert_eq!(pool.active_process_count(), 0);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while unsafe { libc::kill(shared_pid, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "shared ACP child {shared_pid} did not terminate after all sessions dropped"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn profile_to_process_spec_resolves_trusted_path_and_strips_managed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("custom-acp");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let profile = AcpProfile {
            label: Some("Custom Agent".into()),
            command: "custom-acp".into(),
            args: vec!["--acp".into()],
            env: BTreeMap::from([("CUSTOM_VAR".into(), "ok".into())]),
            shared_process: true,
        };
        let path = std::env::join_paths([Path::new("."), dir.path()]).unwrap();
        let spec = profile
            .to_process_spec("custom", &path, dir.path(), &["MANAGED_SECRET".to_owned()])
            .unwrap();
        assert_eq!(spec.program, bin);
        assert_eq!(spec.agent_name, "Custom Agent");
        assert!(spec.shared_process);
        let cmd = spec.to_command();
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("CUSTOM_VAR"), Some(OsStr::new("ok")))));
        assert!(envs.contains(&(OsStr::new("MANAGED_SECRET"), None)));
        assert!(envs.contains(&(OsStr::new("OPENAI_API_KEY"), None)));
    }

    #[test]
    fn shared_acp_retiring_session_blocks_conflicting_load_rolls_back_failed_load_and_isolates_late_events()
     {
        const RETIRING_ACP_SCRIPT: &str = r#"
import json, os, sys, threading, time
from pathlib import Path

gate_file = Path(os.environ["ACP_GATE_FILE"])
cancelled_ack = Path(os.environ["ACP_CANCEL_SEEN_FILE"])
fail_once = {"done": False}
write_lock = threading.Lock()

def send(**msg):
    with write_lock:
        print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

def finish_after_gate(req_id, sid):
    while not gate_file.exists():
        time.sleep(0.01)
    # Emit late update and final cancelled reply after subscriber A already dropped.
    send(method="session/update", params={"sessionId": sid, "chunk": "late-from-A"})
    send(id=req_id, result={"stopReason": "cancelled"})

for raw in sys.stdin:
    frame = json.loads(raw)
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        send(id=req_id, result={"protocolVersion": 1})
    elif method == "session/new":
        send(id=req_id, result={"sessionId": "shared-sid-1"})
    elif method == "session/cancel":
        cancelled_ack.write_text(params["sessionId"])
    elif method == "session/load":
        sid = params["sessionId"]
        if sid == "transient-fail" and not fail_once["done"]:
            fail_once["done"] = True
            send(id=req_id, error={"code": -32001, "message": "temporary load failure"})
        else:
            send(method="session/update", params={"sessionId": sid, "chunk": f"loaded:{sid}"})
            send(id=req_id, result={"sessionId": sid})
    elif method == "session/prompt":
        sid = params["sessionId"]
        text = params["prompt"][0]["text"]
        if text == "hold-until-gate":
            threading.Thread(target=finish_after_gate, args=(req_id, sid), daemon=True).start()
        else:
            send(method="session/update", params={"sessionId": sid, "chunk": f"b-reply:{text}"})
            send(id=req_id, result={"stopReason": "end_turn"})
"#;

        let dir = tempfile::tempdir().unwrap();
        let gate_file = dir.path().join("release.gate");
        let cancel_seen = dir.path().join("cancel.seen");
        let pool = SharedAcpPool::new();
        let mut spec = AcpProcessSpec::new("python3");
        spec.agent_name = "RetiringMock".into();
        spec.args = vec!["-u".into(), "-c".into(), RETIRING_ACP_SCRIPT.into()];
        spec.cwd = Some(dir.path().to_path_buf());
        spec.shared_process = true;
        spec.env
            .insert("ACP_GATE_FILE".into(), gate_file.display().to_string());
        spec.env.insert(
            "ACP_CANCEL_SEEN_FILE".into(),
            cancel_seen.display().to_string(),
        );

        let (tx_a, rx_a) = mpsc::channel();
        let (tx_b, rx_b) = mpsc::channel();
        let sub_a = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_a.send(ev);
        })
        .unwrap();
        let sub_b = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_b.send(ev);
        })
        .unwrap();

        sub_a.initialize(1, json!({"protocolVersion": 1})).unwrap();
        sub_b.initialize(1, json!({"protocolVersion": 1})).unwrap();
        let _ = rx_a.recv_timeout(Duration::from_secs(5)).unwrap();
        let _ = rx_b.recv_timeout(Duration::from_secs(5)).unwrap();

        // 1. Failed `session/load` rolls back `Pending` ownership so a retry or another subscriber can bind it.
        sub_b
            .session_load(2, json!({"sessionId": "transient-fail"}))
            .unwrap();
        assert!(matches!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 2,
                result: Err(_)
            }
        ));
        let (tx_c, rx_c) = mpsc::channel();
        let sub_c = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_c.send(ev);
        })
        .unwrap();
        sub_c
            .session_load(3, json!({"sessionId": "transient-fail"}))
            .unwrap();
        assert_eq!(
            rx_c.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "transient-fail", "chunk": "loaded:transient-fail"}))
        );
        assert!(matches!(
            rx_c.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 3,
                result: Ok(_)
            }
        ));
        drop(sub_c);

        // 2. Subscriber A opens `shared-sid-1`, starts an in-flight prompt, and drops mid-prompt.
        sub_a.session_new(10, json!({})).unwrap();
        let Event::Reply {
            id: 10,
            result: Ok(opened),
        } = rx_a.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected session/new reply");
        };
        assert_eq!(opened["sessionId"], "shared-sid-1");

        sub_a
            .session_prompt(
                11,
                json!({"sessionId": "shared-sid-1", "prompt": [{"type": "text", "text": "hold-until-gate"}]}),
            )
            .unwrap();
        drop(sub_a);

        // Wait until the shared process sent `session/cancel` for A's retiring prompt.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !cancel_seen.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "expected detach_subscriber to emit session/cancel"
            );
            thread::sleep(Duration::from_millis(10));
        }

        // While `shared-sid-1` is `Retiring`, Subscriber B MUST be blocked from loading or prompting it!
        let conflict = sub_b
            .session_load(20, json!({"sessionId": "shared-sid-1"}))
            .unwrap_err();
        assert_eq!(conflict.kind(), io::ErrorKind::PermissionDenied);

        // Release the gate so A's cancelled prompt emits its late update + reply and finishes retiring.
        std::fs::write(&gate_file, "go").unwrap();
        let settle_deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match sub_b.session_load(21, json!({"sessionId": "shared-sid-1"})) {
                Ok(()) => break,
                Err(_) if std::time::Instant::now() < settle_deadline => {
                    thread::sleep(Duration::from_millis(15));
                }
                Err(err) => panic!("retiring session never released after settlement: {err}"),
            }
        }

        // Subscriber B MUST NEVER receive A's `late-from-A` update — only its own `loaded:shared-sid-1`!
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "shared-sid-1", "chunk": "loaded:shared-sid-1"}))
        );
        assert!(matches!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 21,
                result: Ok(_)
            }
        ));

        sub_b
            .session_prompt(
                22,
                json!({"sessionId": "shared-sid-1", "prompt": [{"type": "text", "text": "clean-takeover"}]}),
            )
            .unwrap();
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "shared-sid-1", "chunk": "b-reply:clean-takeover"}))
        );
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 22,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );
    }

    #[test]
    fn shared_acp_permission_hook_releases_inner_lock_for_reentrant_calls_and_stale_close_preserves_replacement()
     {
        let dir = tempfile::tempdir().unwrap();
        let pool = SharedAcpPool::new();
        let session_slot: Arc<Mutex<Option<Arc<AcpSession>>>> = Arc::new(Mutex::new(None));
        let hook_slot = Arc::clone(&session_slot);
        let (hook_ran_tx, hook_ran_rx) = mpsc::channel();

        let mut spec = AcpProcessSpec::new("python3");
        spec.agent_name = "ReentrantHookMock".into();
        spec.args = vec!["-u".into(), "-c".into(), MOCK_MULTIPLEX_ACP.into()];
        spec.cwd = Some(dir.path().to_path_buf());
        spec.shared_process = true;
        spec.permission_hook = Some(Arc::new(move |_id, params| {
            let sid = params["sessionId"].as_str().unwrap();
            // Re-enter `AcpSession` from inside `permission_hook` (`send_notify` acquires `self.inner.lock()`).
            // Holding `self.inner` across `hook()` would deadlock immediately here!
            if let Some(sess) = hook_slot.lock().unwrap().as_ref().cloned() {
                sess.session_cancel(sid).unwrap();
            }
            let _ = hook_ran_tx.send(true);
            Some(json!({"outcome":{"outcome":"selected","optionId":"reentrant-allow"}}))
        }));

        let (tx, rx) = mpsc::channel();
        let session = Arc::new(
            AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
                let _ = tx.send(ev);
            })
            .unwrap(),
        );
        *session_slot.lock().unwrap() = Some(Arc::clone(&session));

        session
            .initialize(1, json!({"protocolVersion": 1}))
            .unwrap();
        let _ = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        session.session_new(2, json!({})).unwrap();
        let Event::Reply {
            id: 2,
            result: Ok(opened),
        } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected session/new reply");
        };
        let sid = opened["sessionId"].as_str().unwrap().to_owned();

        session
            .session_prompt(
                3,
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": "ask-perm"}]}),
            )
            .unwrap();
        assert!(hook_ran_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": sid, "chunk": "perm:reentrant-allow"}))
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 3,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        // P2 #4: Verify a stale `Event::Closed` callback on a superseded `SharedAcpProcess`
        // never evicts a newer replacement `Arc<SharedAcpProcess>` stored at the same `key`!
        let SessionInner::Shared { process: first, .. } = &session.inner else {
            unreachable!()
        };
        let first_proc = Arc::clone(first);
        // Mark `first_proc` closed before acquiring a replacement under the same key.
        first_proc.inner.lock().unwrap().closed_reason = Some("superseded".into());
        let (_tx2, _rx2) = mpsc::channel();
        let replacement_session =
            AcpSession::spawn_in_pool(&pool, &spec, move |ev| drop(_tx2.send(ev))).unwrap();
        let SessionInner::Shared {
            process: replacement_proc,
            ..
        } = &replacement_session.inner
        else {
            unreachable!()
        };
        assert!(!Arc::ptr_eq(&first_proc, replacement_proc));

        // Firing late `Event::Closed` on `first_proc` must leave `replacement_proc` in the pool!
        first_proc.handle_transport_event(Event::Closed("late-close".into()));
        assert_eq!(pool.active_process_count(), 1);
        let current_in_pool = pool
            .entries
            .lock()
            .unwrap()
            .get(&first_proc.key)
            .cloned()
            .expect("replacement process must remain in pool");
        assert!(Arc::ptr_eq(&current_in_pool, replacement_proc));

        *session_slot.lock().unwrap() = None;
    }

    #[test]
    fn shared_acp_session_fork_binds_forked_session_to_new_subscriber_while_preserving_source_owner()
     {
        const FORK_MOCK_ACP: &str = r#"
import json, sys

def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

for raw in sys.stdin:
    frame = json.loads(raw)
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        send(id=req_id, result={"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"fork": {}}}})
    elif method == "session/new":
        send(id=req_id, result={"sessionId": "src-1"})
    elif method == "session/fork":
        source_sid = params["sessionId"]
        fork_sid = params.get("requestedForkId") or "fork-2"
        send(id=req_id, result={"sessionId": fork_sid, "forkedFrom": source_sid})
    elif method == "session/prompt":
        sid = params["sessionId"]
        text = params["prompt"][0]["text"]
        send(method="session/update", params={"sessionId": sid, "chunk": f"{sid}:{text}"})
        send(id=req_id, result={"stopReason": "end_turn"})
"#;

        let dir = tempfile::tempdir().unwrap();
        let pool = SharedAcpPool::new();
        let mut spec = AcpProcessSpec::new("python3");
        spec.agent_name = "ForkMultiplexMock".into();
        spec.args = vec!["-u".into(), "-c".into(), FORK_MOCK_ACP.into()];
        spec.cwd = Some(dir.path().to_path_buf());
        spec.shared_process = true;

        let (tx_a, rx_a) = mpsc::channel();
        let (tx_b, rx_b) = mpsc::channel();
        let sub_a = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_a.send(ev);
        })
        .unwrap();
        let sub_b = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_b.send(ev);
        })
        .unwrap();
        assert_eq!(pool.active_process_count(), 1);

        sub_a.initialize(1, json!({"protocolVersion": 1})).unwrap();
        sub_b.initialize(1, json!({"protocolVersion": 1})).unwrap();
        let _ = rx_a.recv_timeout(Duration::from_secs(5)).unwrap();
        let _ = rx_b.recv_timeout(Duration::from_secs(5)).unwrap();

        // Subscriber A opens and owns `"src-1"`.
        sub_a.session_new(10, json!({})).unwrap();
        let Event::Reply {
            id: 10,
            result: Ok(opened),
        } = rx_a.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected session/new reply for sub_a");
        };
        assert_eq!(opened["sessionId"], "src-1");

        // Subscriber B forks `"src-1"` into `"fork-2"` on the SAME shared ACP process.
        sub_b
            .request(20, "session/fork", json!({"sessionId": "src-1"}))
            .unwrap();
        let Event::Reply {
            id: 20,
            result: Ok(forked),
        } = rx_b.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected session/fork reply for sub_b");
        };
        assert_eq!(forked["sessionId"], "fork-2");

        // Subscriber A retains full ownership of `"src-1"` (and cannot touch `"fork-2"`).
        assert_eq!(
            sub_b
                .session_prompt(
                    99,
                    json!({"sessionId": "src-1", "prompt": [{"type": "text", "text": "hijack-src"}]}),
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            sub_a
                .session_prompt(
                    99,
                    json!({"sessionId": "fork-2", "prompt": [{"type": "text", "text": "hijack-fork"}]}),
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        sub_a
            .session_prompt(
                11,
                json!({"sessionId": "src-1", "prompt": [{"type": "text", "text": "from-a"}]}),
            )
            .unwrap();
        sub_b
            .session_prompt(
                21,
                json!({"sessionId": "fork-2", "prompt": [{"type": "text", "text": "from-b"}]}),
            )
            .unwrap();

        assert_eq!(
            rx_a.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "src-1", "chunk": "src-1:from-a"}))
        );
        assert_eq!(
            rx_a.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 11,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "fork-2", "chunk": "fork-2:from-b"}))
        );
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 21,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );

        // If a server attempts to return an already-owned sessionId (`"src-1"` or `"fork-2"`),
        // the conflicting fork reply is rejected without stealing either existing session!
        let (tx_c, rx_c) = mpsc::channel();
        let sub_c = AcpSession::spawn_in_pool(&pool, &spec, move |ev| {
            let _ = tx_c.send(ev);
        })
        .unwrap();
        sub_c.initialize(1, json!({"protocolVersion": 1})).unwrap();
        let _ = rx_c.recv_timeout(Duration::from_secs(5)).unwrap();
        for colliding in ["src-1", "fork-2"] {
            sub_c
                .request(
                    30,
                    "session/fork",
                    json!({"sessionId": "src-1", "requestedForkId": colliding}),
                )
                .unwrap();
            assert!(matches!(
                rx_c.recv_timeout(Duration::from_secs(5)).unwrap(),
                Event::Reply {
                    id: 30,
                    result: Err(_)
                }
            ));
        }
        // Both A and B continue to own `"src-1"` and `"fork-2"` undisturbed.
        sub_a
            .session_prompt(
                12,
                json!({"sessionId": "src-1", "prompt": [{"type": "text", "text": "still-a"}]}),
            )
            .unwrap();
        sub_b
            .session_prompt(
                22,
                json!({"sessionId": "fork-2", "prompt": [{"type": "text", "text": "still-b"}]}),
            )
            .unwrap();
        assert_eq!(
            rx_a.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "src-1", "chunk": "src-1:still-a"}))
        );
        assert_eq!(
            rx_a.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 12,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Update(json!({"sessionId": "fork-2", "chunk": "fork-2:still-b"}))
        );
        assert_eq!(
            rx_b.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Reply {
                id: 22,
                result: Ok(json!({"stopReason": "end_turn"})),
            }
        );
    }
}
