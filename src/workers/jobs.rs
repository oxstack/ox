use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
};

use crate::provider::RelayError;

/// A worker limit from an environment variable. Unset or zero means no limit.
fn env_limit(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
}
const MAX_RETAINED: usize = 128;
const MAX_TEXT: usize = 64 * 1024;
const MAX_TASK_BYTES: usize = 128 * 1024;
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// Default upper bound for a single worker stdout JSON-RPC line so a
/// misbehaving child printing unbounded non-newline output cannot OOM the
/// gateway process. Override with `OX_WORKER_MAX_STDOUT_LINE_BYTES` (`0`
/// disables the limit).
pub(super) const MAX_STDOUT_LINE_BYTES: usize = 64 * 1024 * 1024;
const STDOUT_LINE_LIMIT_ENV: &str = "OX_WORKER_MAX_STDOUT_LINE_BYTES";
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_FLUSH_GRACE: Duration = Duration::from_secs(2);

/// Resolve the effective child stdout line limit from `OX_WORKER_MAX_STDOUT_LINE_BYTES`:
/// - unset or invalid -> `Some(default)`
/// - `0` -> `None` (unlimited)
/// - positive integer -> `Some(value)`
pub(super) fn stdout_line_limit(default: usize) -> Option<usize> {
    parse_stdout_line_limit(
        std::env::var(STDOUT_LINE_LIMIT_ENV).ok().as_deref(),
        default,
    )
}

fn parse_stdout_line_limit(raw: Option<&str>, default: usize) -> Option<usize> {
    match raw.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(0) => None,
        Some(limit) => Some(limit),
        None => Some(default),
    }
}

/// Cancel-safe bounded line reader for child stdout pipes.
/// Partial bytes stay in `self.buf` across `tokio::select!` cancellations, and
/// buffered memory never grows past `limit + 1` when a limit is configured.
pub(super) struct BoundedLines<R> {
    reader: BufReader<R>,
    buf: Vec<u8>,
    limit: Option<usize>,
}

impl<R: AsyncRead + Unpin> BoundedLines<R> {
    pub(super) fn new(reader: R, limit: Option<usize>) -> Self {
        Self {
            reader: BufReader::new(reader),
            buf: Vec::new(),
            limit,
        }
    }

    pub(super) async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let raw = std::mem::take(&mut self.buf);
                if let Some(limit) = self.limit
                    && raw.len() > limit
                {
                    return Err(line_too_long(limit));
                }
                return finish_line(raw).map(Some);
            }
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                let trailing_cr = if pos > 0 {
                    chunk[pos - 1] == b'\r'
                } else {
                    self.buf.last() == Some(&b'\r')
                };
                let content_len = self.buf.len() + pos - usize::from(trailing_cr);
                if let Some(limit) = self.limit
                    && content_len > limit
                {
                    self.reader.consume(pos + 1);
                    self.buf.clear();
                    return Err(line_too_long(limit));
                }
                self.buf.extend_from_slice(&chunk[..pos]);
                self.reader.consume(pos + 1);
                let mut raw = std::mem::take(&mut self.buf);
                if trailing_cr {
                    raw.pop();
                }
                return finish_line(raw).map(Some);
            }
            let n = chunk.len();
            let next_len = self.buf.len() + n;
            // Allow one extra byte only if it is a trailing `\r` that could be
            // followed immediately by `\n` in the next chunk.
            if let Some(limit) = self.limit
                && (next_len > limit + 1 || (next_len == limit + 1 && chunk.last() != Some(&b'\r')))
            {
                self.reader.consume(n);
                self.buf.clear();
                return Err(line_too_long(limit));
            }
            self.buf.extend_from_slice(chunk);
            self.reader.consume(n);
        }
    }
}

fn line_too_long(limit: usize) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "worker stdout line exceeded {limit}-byte limit (set {STDOUT_LINE_LIMIT_ENV}=0 to disable)"
        ),
    )
}

fn finish_line(raw: Vec<u8>) -> std::io::Result<String> {
    String::from_utf8(raw).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub(super) struct PreparedStart {
    request: Start,
    writes: bool,
    cwd: std::path::PathBuf,
    command: Command,
    home: std::path::PathBuf,
}

impl PreparedStart {
    /// Resolve the checkout and build the worker command off the `Jobs` mutex
    /// and off the Tokio async worker thread.
    pub(super) fn prepare(
        request: Start,
        writes: bool,
        home: &Path,
        cwd: &Path,
    ) -> Result<Self, String> {
        let cwd = crate::worker_checkout::resolve(cwd, request.checkout.as_deref(), false)?;
        let command = request
            .command(home, &cwd)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            request,
            writes,
            cwd,
            command,
            home: home.to_owned(),
        })
    }
}

#[derive(Default)]
pub(super) struct Jobs {
    entries: BTreeMap<u64, Job>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    #[serde(default)]
    pub host: Option<String>,
    pub needs: Option<Value>,
    pub placement: Option<String>,
    pub runtime: Runtime,
    mode: Mode,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    checkout: Option<std::path::PathBuf>,
    task: String,
    /// Legacy: false means read, true means write. Capped by the parent's mode.
    #[serde(default)]
    workspace_write: Option<bool>,
    /// `inherit` (default) or a lower level: read, write, classifier or yolo.
    /// Never above the parent's own mode.
    #[serde(default)]
    permission_mode: Option<String>,
    /// Wall-clock limit in minutes. Falls back to OX_WORKER_MAX_MINUTES when set.
    #[serde(default)]
    max_minutes: Option<u32>,
    /// Who pays, stated explicitly: `api` (the provider of the alias in `model`) or
    /// `subscription`. Absent keeps the old inference: an alias is API, none is the
    /// selected runtime’s subscription.
    #[serde(default)]
    billing: Option<Billing>,
    /// The exact Claude subscription model to pin before the first inference, such as
    /// `claude-fable-5-2`. Refused with an API alias; never falls back to another model.
    #[serde(default)]
    pub subscription_model: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Billing {
    Api,
    Subscription,
}

/// The canonical level name of a permission mode, or None for inherit.
pub(super) fn permission_level(text: &str) -> Result<Option<&'static str>, String> {
    Ok(Some(
        match text
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "inherit" | "" => return Ok(None),
            "read" | "read_only" | "readonly" | "plan" | "default" => "read",
            "write" | "workspace" | "workspace_write" | "accept_edits" => "write",
            "classifier" | "auto_review" | "auto" => "classifier",
            "yolo" | "bypass" | "bypass_permissions" => "yolo",
            _ => {
                return Err(
                    "permission_mode must be inherit, read, write, classifier or yolo.".into(),
                );
            }
        },
    ))
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Runtime {
    Codex,
    Claude,
    Antigravity,
    /// Runs only as a session the OX session host owns, on an OX API model.
    #[serde(rename = "opencode")]
    OpenCode,
}

const OPENCODE_NEEDS_HOST: &str =
    "An OpenCode worker runs on the OX session host. Start OX Desktop or run ox host install.";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Session,
    Goal,
    Workflow,
}

/// Keep generated worker job IDs within 46 bits (1..=70_368_744_177_663, at most
/// 14 decimal digits, strictly below 10^14) so IEEE-754 doubles and 15-significant-digit
/// JSON/float formatters never round them or emit scientific notation.
pub(crate) const MAX_JOB_ID: u64 = (1u64 << 46) - 1;

pub(super) fn next_random_job_id() -> Result<u64, String> {
    loop {
        let candidate = getrandom::u64().map_err(|e| e.to_string())? & MAX_JOB_ID;
        if candidate > 0 {
            return Ok(candidate);
        }
    }
}

fn parse_job_id_str(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('0')
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    trimmed.parse::<u64>().ok().filter(|id| *id > 0)
}

fn deserialize_job_id<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct JobIdVisitor;

    impl serde::de::Visitor<'_> for JobIdVisitor {
        type Value = u64;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a positive integer or decimal string worker job ID")
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<u64, E> {
            (value > 0)
                .then_some(value)
                .ok_or_else(|| E::custom("job_id must be a positive integer"))
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<u64, E> {
            u64::try_from(value)
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| E::custom("job_id must be a positive integer"))
        }

        fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<u64, E> {
            if value.is_finite()
                && value >= 1.0
                && value < ((1u64 << 53) as f64)
                && value.fract() == 0.0
            {
                Ok(value as u64)
            } else {
                Err(E::custom("job_id must be an exact positive integer"))
            }
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<u64, E> {
            parse_job_id_str(value)
                .ok_or_else(|| E::custom("job_id must be a positive decimal integer string"))
        }
    }

    deserializer.deserialize_any(JobIdVisitor)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobId {
    #[serde(deserialize_with = "deserialize_job_id")]
    pub job_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Steer {
    #[serde(deserialize_with = "deserialize_job_id")]
    pub job_id: u64,
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    #[serde(deserialize_with = "deserialize_job_id")]
    pub job_id: u64,
    pub request_id: Value,
    #[serde(default)]
    pub choice: Option<usize>,
    #[serde(default)]
    pub answers: Option<Vec<String>>,
}

struct Instruction {
    text: String,
    reply: oneshot::Sender<Result<Value, String>>,
}

struct Job {
    sender: mpsc::Sender<Instruction>,
    state: Arc<Mutex<State>>,
    task: AbortHandle,
    writes: bool,
}

struct State {
    checkout: std::path::PathBuf,
    pub runtime: Runtime,
    mode: Mode,
    can_steer: bool,
    messages: VecDeque<Value>,
    status: &'static str,
    native_session: Option<String>,
    progress: String,
    result: Option<String>,
    error: Option<String>,
    model: String,
    started: std::time::Instant,
    max_minutes: Option<u64>,
    warning: Option<String>,
    models: Models,
}

/// A worker's billing route and its requested, pinned and answering models.
#[derive(Default)]
struct Models {
    subscription: bool,
    requested: Option<String>,
    /// The exact model the worker's own picker resolved the request to.
    pinned: Option<String>,
    /// Models that answered top-level turns, first one first.
    answering: Vec<String>,
}

impl Models {
    fn of(request: &Start) -> Self {
        Self {
            subscription: request.model.is_none(),
            requested: request
                .subscription_model
                .clone()
                .or_else(|| request.model.clone()),
            ..Self::default()
        }
    }
    fn answered(&mut self, model: &str) {
        if !self.answering.iter().any(|m| m == model) && self.answering.len() < 8 {
            self.answering.push(model.to_owned());
        }
    }
    fn report(&self, runtime: Runtime) -> Value {
        use crate::claude_models::{differs_warning, model_state, same_model};
        let pinned = self.pinned.as_deref();
        let actual = self.answering.first().map(String::as_str);
        let other = pinned.and_then(|p| self.answering.iter().find(|a| !same_model(p, a)));
        let state = match other {
            Some(_) => "differs",
            None => model_state(pinned, actual),
        };
        json!({
            "billing": if self.subscription { "subscription" } else { "api" },
            "billing_label": match (self.subscription, runtime) {
                (true, Runtime::Claude) => "Claude subscription".to_owned(),
                (true, Runtime::Codex) => "ChatGPT subscription".to_owned(),
                (true, Runtime::Antigravity) => "Google Antigravity".to_owned(),
                (false, _) | (true, Runtime::OpenCode) => format!("OX API · {}", self.requested.as_deref().unwrap_or("")),
            },
            "requested_model": self.requested,
            "pinned_model": pinned,
            "actual_model": actual,
            "also_answered": self.answering.get(1..).unwrap_or_default(),
            "model_state": state,
            "model_warning": pinned.zip(other).map(|(p, o)| differs_warning(p, o)),
        })
    }
}

impl State {
    fn record(&mut self, role: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.messages.len() == 32 {
            self.messages.pop_front();
        }
        self.messages.push_back(
            json!({"role":role,"text":&text[..text.floor_char_boundary(MAX_MESSAGE_BYTES)]}),
        );
    }

    fn summary(&self, job_id: u64) -> Value {
        let mut summary = json!({
            "job_id": job_id, "mode":self.mode, "runtime":self.runtime,
            "can_steer": self.can_steer && self.status == "running",
            "status": self.status,
            "checkout": self.checkout,
            "model": self.model,
            "native_session": self.native_session,
            "progress": self.progress,
            "result": self.result,
            "error": self.error,
            "elapsed_seconds": self.started.elapsed().as_secs(),
            "max_minutes": self.max_minutes,
            "warning": self.warning,
        });
        if let (Some(out), Value::Object(models)) =
            (summary.as_object_mut(), self.models.report(self.runtime))
        {
            out.extend(models);
        }
        summary
    }
    fn snapshot(&self, job_id: u64) -> Value {
        let mut result = self.summary(job_id);
        result["messages"] = json!(self.messages);
        result
    }
}

impl Jobs {
    pub(super) fn list(&self) -> Value {
        json!({"jobs":self.entries.iter().map(|(id,job)|job.state.lock().unwrap().summary(*id)).collect::<Vec<_>>()})
    }

    pub(super) fn steer(
        &self,
        request: Steer,
        secrets: &[String],
    ) -> Result<oneshot::Receiver<Result<Value, String>>, String> {
        let job = self
            .entries
            .get(&request.job_id)
            .ok_or("Unknown worker in this OX launch.")?;
        let state = job.state.lock().unwrap();
        if state.status != "running" || !state.can_steer {
            return Err("This worker is not accepting input.".into());
        }
        let text = request.text.trim();
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err("Send a nonempty worker message of at most 64 KiB.".into());
        }
        let (reply, received) = oneshot::channel();
        job.sender
            .try_send(Instruction {
                text: clean(text, secrets),
                reply,
            })
            .map_err(|_| "Worker input is busy or closed.")?;
        Ok(received)
    }

    /// Whether the opt-in worker count limit is reached. No limit never is.
    fn slots_full(&self, cap: Option<u64>) -> bool {
        cap.is_some_and(|cap| {
            self.entries
                .values()
                .filter(|job| !job.task.is_finished())
                .count()
                >= cap as usize
        })
    }
    pub(super) fn slots_full_for_env(&self) -> bool {
        self.slots_full(env_limit("OX_WORKER_MAX_PER_PARENT"))
    }
    pub(super) fn start_prepared(
        &mut self,
        prepared: PreparedStart,
        secrets: Arc<Vec<String>>,
    ) -> Result<Value, String> {
        let PreparedStart {
            request,
            writes,
            cwd,
            command,
            home,
        } = prepared;
        if self.slots_full_for_env() {
            return Err("All background worker slots are in use. Wait for one to finish or cancel one. The limit is OX_WORKER_MAX_PER_PARENT.".into());
        }
        let warning = self.write_overlap(writes, &cwd);
        let max_minutes = request
            .max_minutes
            .map(u64::from)
            .or_else(|| env_limit("OX_WORKER_MAX_MINUTES"));
        if self.entries.len() >= MAX_RETAINED
            && let Some(id) = self
                .entries
                .iter()
                .find(|(_, job)| job.task.is_finished())
                .map(|(id, _)| *id)
        {
            self.entries.remove(&id);
        }
        // Worker IDs appear in archived transcripts. Never recycle a small counter on reconnect.
        let id = loop {
            let candidate = next_random_job_id()?;
            if !self.entries.contains_key(&candidate) {
                break candidate;
            }
        };
        let (sender, instructions) = mpsc::channel(4);
        let state = Arc::new(Mutex::new(State {
            checkout: cwd.clone(),
            status: "running",
            can_steer: false,
            runtime: request.runtime,
            mode: request.mode,
            messages: VecDeque::new(),
            model: request
                .model
                .clone()
                .unwrap_or_else(|| match request.runtime {
                    Runtime::Claude => "Claude subscription".into(),
                    Runtime::Codex => "ChatGPT subscription".into(),
                    Runtime::Antigravity => "Google Antigravity".into(),
                    Runtime::OpenCode => "OX API".into(),
                }),
            native_session: None,
            progress: request
                .claude_fallback_notice()
                .unwrap_or("Starting the stock client")
                .to_owned(),
            result: None,
            error: None,
            started: std::time::Instant::now(),
            max_minutes,
            warning,
            models: Models::of(&request),
        }));
        state
            .lock()
            .unwrap()
            .record("user", &clean(&request.task, &secrets));
        let initial = state.lock().unwrap().snapshot(id);
        let handle = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let work = async {
                    match request.runtime {
                        Runtime::Codex => {
                            run_codex(command, &request, &state, &secrets, instructions).await
                        }
                        Runtime::Claude => {
                            run_claude(
                                command,
                                &request,
                                &state,
                                &secrets,
                                instructions,
                                Some(&home),
                            )
                            .await
                        }
                        Runtime::Antigravity => {
                            run_antigravity(command, &request, &state, &secrets, instructions).await
                        }
                        // `command` refused it before this task was spawned.
                        Runtime::OpenCode => Err(OPENCODE_NEEDS_HOST.into()),
                    }
                };
                let result = match max_minutes {
                    None => work.await,
                    Some(minutes) => {
                        match tokio::time::timeout(Duration::from_secs(minutes * 60), work).await {
                            Ok(result) => result,
                            Err(_) => Err(format!(
                                "Worker stopped after {minutes} minutes (time limit)."
                            )
                            .into()),
                        }
                    }
                };
                let mut state = state.lock().unwrap();
                if state.status == "cancelled" {
                    return;
                }
                match result {
                    Ok(status) => state.status = status,
                    Err(error) => {
                        state.status = "failed";
                        state.error = Some(clean(&error.to_string(), &secrets));
                    }
                }
            }
        });
        self.entries.insert(
            id,
            Job {
                sender,
                state,
                task: handle.abort_handle(),
                writes,
            },
        );
        Ok(initial)
    }

    /// A caution when this write worker starts beside another running write worker.
    fn write_overlap(&self, writes: bool, checkout: &Path) -> Option<String> {
        (writes
            && self
                .entries
                .values()
                .any(|job| job.writes && !job.task.is_finished() && job.state.lock().unwrap().checkout == checkout))
        .then(|| {
            "Another worker had write access to this checkout when this job started. Use a separate git worktree for independent edits."
                .to_owned()
        })
    }

    pub(super) fn has(&self, id: u64) -> bool {
        self.entries.contains_key(&id)
    }

    pub(super) fn status(&self, id: JobId) -> Result<Value, String> {
        self.entries
            .get(&id.job_id)
            .map(|job| job.state.lock().unwrap().snapshot(id.job_id))
            .ok_or_else(|| "Unknown worker job in this ox launch.".into())
    }

    pub(super) fn cancel(&mut self, id: JobId) -> Result<Value, String> {
        let job = self
            .entries
            .get(&id.job_id)
            .ok_or("Unknown worker job in this ox launch.")?;
        let mut state = job.state.lock().unwrap();
        if state.status == "running" {
            job.task.abort();
            state.status = "cancelled";
        }
        Ok(state.snapshot(id.job_id))
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        for job in self.entries.values() {
            job.task.abort();
        }
    }
}

impl Start {
    /// The launch the session host receives. Secrets are removed from the task first.
    pub(super) fn host_start(&self, secrets: &[String]) -> Value {
        let mut start = json!({
            "parent": "",
            "runtime": self.runtime,
            "model": self.model,
            "mode": self.mode,
            "task": crate::upstream::redact(&self.task, secrets),
            "write": self.workspace_write,
            "max_minutes": self.max_minutes,
            "permission": self.permission_mode.as_deref().map(|m| permission_level(m).ok().flatten().unwrap_or("inherit")),
        });
        if let Some(needs) = &self.needs {
            start["needs"] = needs.clone();
        }
        if let Some(rule) = &self.placement {
            start["placement"] = json!(rule);
        }
        if let Some(host) = self.host.as_deref() {
            start["host"] = json!(host);
        }
        if let Some(path) = &self.checkout {
            start["checkout"] = json!(path);
        }
        // Sent only when pinned, so an unpinned launch still reaches an older host, and
        // a pinned one is refused there instead of running the account default.
        if let Some(model) = &self.subscription_model {
            start["subscription_model"] = json!(model);
        }
        start
    }
    /// Without a session host the gateway cannot verify the parent's mode: it
    /// starts read workers by default and write workers on request, as before.
    pub(super) fn writes(&self) -> Result<bool, String> {
        match self
            .permission_mode
            .as_deref()
            .map(permission_level)
            .transpose()?
            .flatten()
        {
            None => Ok(self.workspace_write.unwrap_or(false)),
            Some("read") => Ok(false),
            Some("write") => Ok(true),
            Some(_) => Err("Classifier and YOLO workers need the OX session host, which asks the operator. Start OX Desktop or run `ox host install`.".into()),
        }
    }
    pub(super) fn validate(&self) -> Result<(), String> {
        if self
            .host
            .as_ref()
            .is_some_and(|h| h.trim().is_empty() || h.len() > 256)
        {
            return Err("Provide a worker host name or ID.".into());
        }
        if self.max_minutes.is_some_and(|m| m == 0 || m > 7 * 24 * 60) {
            return Err("max_minutes must be between 1 and 10080.".into());
        }
        if let Some(mode) = &self.permission_mode {
            permission_level(mode)?;
        }
        if self.task.trim().is_empty() || self.task.len() > MAX_TASK_BYTES {
            return Err("Provide a task of up to 128 KiB.".into());
        }
        if self.runtime == Runtime::OpenCode && self.model.is_none() {
            return Err(
                "OpenCode runs on OX API models and has no subscription route. Provide a model alias."
                    .into(),
            );
        }
        if self.mode == Mode::Goal
            && (!matches!(self.runtime, Runtime::Codex | Runtime::Antigravity)
                || self.task.chars().count() > 4000)
        {
            return Err(
                "Goal mode requires Codex or Antigravity and an objective of at most 4,000 characters."
                    .into(),
            );
        }
        if self.mode == Mode::Workflow && self.runtime != Runtime::Claude {
            return Err("Workflow mode requires Claude Code.".into());
        }
        if self.runtime == Runtime::Antigravity
            && (self.model.is_some() || self.billing == Some(Billing::Api))
        {
            return Err(
                "Antigravity uses your Google account. Use subscription_model to pin an Antigravity model instead of an OX API alias."
                    .into(),
            );
        }
        if self.model.as_ref().is_some_and(|model| {
            model.trim().is_empty() || model.len() > 256 || model.starts_with('-')
        }) {
            return Err("Provide an ox model alias of up to 256 bytes.".into());
        }
        match (self.billing, &self.model, &self.subscription_model) {
            (_, Some(_), Some(_)) | (Some(Billing::Subscription), Some(_), None) => {
                return Err("model is an ox API alias, billed by its provider. Leave model out for a subscription. An exact Codex, Claude, or Antigravity account model goes in subscription_model. Nothing was started.".into());
            }
            (Some(Billing::Api), None, _) => {
                return Err("billing api needs an ox API model alias in model. Check list_ox_models. Nothing was started.".into());
            }
            _ => {}
        }
        if let Some(pinned) = &self.subscription_model {
            if !matches!(
                self.runtime,
                Runtime::Codex | Runtime::Claude | Runtime::Antigravity
            ) {
                return Err(
                    "subscription_model pins a Codex, Claude, or Antigravity account model. OpenCode runs only on OX API aliases."
                        .into(),
                );
            }
            if !crate::claude_models::valid_model(pinned) {
                return Err(
                    "Provide an account model ID such as gpt-5.4, claude-fable-5-2, or gemini-4-neon-high."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn command(&self, home: &Path, cwd: &Path) -> Result<Command, RelayError> {
        // A no-host subscription worker carries its sandbox settings inside the
        // checked account overlay, so the contract's own --settings is dropped.
        let mut overlay = false;
        if self.runtime == Runtime::OpenCode {
            return Err(OPENCODE_NEEDS_HOST.into());
        }
        let mut command = if self.runtime == Runtime::Antigravity {
            let program = super::antigravity::executable().ok_or(
                "Install the official Antigravity CLI (agy) on this host and run agy acp --login.",
            )?;
            let mut command = Command::new(program);
            super::antigravity::configure_env(&mut command);
            command.arg("acp").stdin(Stdio::piped());
            command
        } else if let Some(model) = &self.model {
            let mut command = Command::new(std::env::current_exe()?);
            let client = match self.runtime {
                Runtime::Codex | Runtime::OpenCode => "codex",
                Runtime::Claude => "claude",
                Runtime::Antigravity => unreachable!("validated above"),
            };
            command.arg(client);
            if self.mode != Mode::Goal {
                command.args(["--model", model]);
            }
            command
        } else if self.runtime == Runtime::Codex {
            if !crate::native::has_saved_account(crate::clients::ClientKind::Codex, home) {
                return Err(
                    "Run ox login chatgpt on this host to use its ChatGPT subscription.".into(),
                );
            }
            crate::native::codex_command(home)?
        } else {
            if !crate::native::has_saved_account(crate::clients::ClientKind::Claude, home) {
                return Err(
                    "Run ox login claude on this host to use a Claude subscription worker.".into(),
                );
            }
            let mut command = if crate::host_lifetime::hosted() {
                let mut wrapper = Command::new(std::env::current_exe()?);
                wrapper.args(["claude", "--subscription"]);
                wrapper
            } else {
                overlay = true;
                let sandbox = self.claude_contract()?.settings().is_some();
                crate::native::claude_subscription_worker_command(home, sandbox)?
            };
            // The pinned model runs from the first turn. run_claude checks it against
            // this process's own picker before sending the task.
            if let Some(model) = &self.subscription_model {
                command.args(["--model", model]);
            }
            command
        };
        command
            .current_dir(cwd)
            .env("CODEX_HOME", home)
            .env_remove(super::TOKEN_ENV);
        // The worker helper registers under this gateway's lease, so the host retires it if the gateway dies.
        crate::host_lifetime::set_parent_lease(&mut command);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        match (self.runtime, self.mode) {
            (Runtime::OpenCode, _) => return Err(OPENCODE_NEEDS_HOST.into()),
            (Runtime::Codex, mode) => {
                if mode == Mode::Goal {
                    command.args(["--enable", "goals"]);
                }
                command
                    .args(["--no-daemon", "app-server", "--listen", "stdio://"])
                    .stdin(Stdio::piped());
            }
            (Runtime::Claude, _) => {
                let contract = self.claude_contract()?;
                command.args([
                    "--print",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--permission-mode",
                    contract.permission_mode(),
                ]);
                // Stock Claude Code merges the sandbox settings with the account settings ox builds.
                let mut policy = contract.args();
                if overlay && let Some(at) = policy.iter().position(|a| a == "--settings") {
                    policy.drain(at..=at + 1);
                }
                command.args(policy);
                command.stdin(Stdio::piped());
            }
            (Runtime::Antigravity, _) => {}
        }
        Ok(command)
    }

    /// The shared Claude worker contract for this request.
    fn claude_contract(&self) -> Result<crate::claude_worker_contract::Contract, RelayError> {
        Ok(crate::claude_worker_contract::Contract::detect(
            self.writes()?,
            self.mode == Mode::Workflow,
        ))
    }

    /// Warn when a Claude write worker's Bash commands can run unsandboxed.
    pub(super) fn claude_fallback_notice(&self) -> Option<&'static str> {
        (self.runtime == Runtime::Claude)
            .then(|| self.claude_contract().ok()?.fallback_notice())
            .flatten()
    }

    fn sandbox(&self) -> &'static str {
        if self.writes().unwrap_or(false) {
            "workspace-write"
        } else {
            "read-only"
        }
    }
}

// Kill the process group on cancellation so a relay and its stock child stop
// together. The group is created for this job and never comes from MCP input.
pub(super) struct WorkerProcess {
    pub(super) child: Child,
    group: Option<u32>,
}

impl WorkerProcess {
    pub(super) fn spawn(mut command: Command) -> Result<Self, RelayError> {
        let child = command
            .spawn()
            .map_err(|error| format!("Could not start the installed worker client: {error}"))?;
        Ok(Self {
            group: child.id(),
            child,
        })
    }

    fn output(&mut self) -> BoundedLines<ChildStdout> {
        BoundedLines::new(
            self.child.stdout.take().expect("worker stdout is piped"),
            stdout_line_limit(MAX_STDOUT_LINE_BYTES),
        )
    }

    /// Wait for the direct child to exit, terminate any surviving descendants
    /// in its process group before reaping the leader (while the PID/PGID is
    /// still pinned and cannot be recycled), then reap the child and clear
    /// `group` so `Drop` never signals a recycled PID.
    pub(super) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        #[cfg(unix)]
        if let Some(group) = self.group {
            let mut delay = Duration::from_millis(1);
            loop {
                match probe_exited_unreaped(group) {
                    ExitedProbe::Running => {
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_millis(25));
                    }
                    ExitedProbe::Exited => {
                        // The leader has exited and is still an unreaped zombie, so
                        // its PID/PGID cannot be reused yet. Kill any surviving
                        // descendants in the process group before reaping it.
                        unsafe { libc::kill(-(group as i32), libc::SIGKILL) };
                        self.group = None;
                        break;
                    }
                    ExitedProbe::Fallback => break,
                }
            }
        }
        let status = self.child.wait().await?;
        self.group = None;
        Ok(status)
    }

    pub(super) async fn wait_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Option<std::io::Result<std::process::ExitStatus>> {
        tokio::time::timeout(timeout, self.wait()).await.ok()
    }
}

#[cfg(unix)]
enum ExitedProbe {
    Running,
    Exited,
    Fallback,
}

#[cfg(unix)]
fn probe_exited_unreaped(pid: u32) -> ExitedProbe {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let ret = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if ret != 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return ExitedProbe::Fallback;
        }
        return if info.si_signo != 0 {
            ExitedProbe::Exited
        } else {
            ExitedProbe::Running
        };
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            unsafe { libc::kill(-(group as i32), libc::SIGKILL) };
        }
        let _ = self.child.start_kill();
    }
}

/// Ask the worker's own Claude Code for its picker and resolve the pinned model,
/// before any user message: an unoffered model ends the job with nothing inferred.
async fn pin_claude_model(
    input: &mut ChildStdin,
    lines: &mut BoundedLines<ChildStdout>,
    requested: &str,
    state: &Mutex<State>,
    home: Option<&Path>,
) -> Result<(), RelayError> {
    const ID: &str = "ox-pin-model";
    write_rpc(input, crate::claude_models::initialize_request(ID)).await?;
    let reply = tokio::time::timeout(RPC_TIMEOUT, async {
        while let Some(line) = lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let r = &event["response"];
            if event["type"] == "control_response" && r["request_id"] == ID {
                return if r["subtype"] == "success" {
                    Ok(r["response"].clone())
                } else {
                    Err(
                        "Claude Code refused to report its model picker. Nothing was billed."
                            .into(),
                    )
                };
            }
        }
        Err::<Value, RelayError>(
            "Claude Code exited before reporting its model picker. Nothing was billed.".into(),
        )
    })
    .await
    .map_err(|_| "Claude Code did not report its model picker in time. Nothing was billed.")??;
    let (version, picker) = super::picker::picker_reply(&reply)?;
    // The worker's own report is the freshest picker: it also refreshes model search.
    if let Some(home) = home {
        super::picker::remember(home, version.as_deref(), &picker);
    }
    let pin = crate::claude_models::resolve(&picker, requested)?;
    let mut state = state.lock().unwrap();
    state.models.pinned = Some(pin.exact);
    state.progress = format!("Pinned to {} on the Claude subscription", pin.display);
    Ok(())
}

async fn run_claude(
    command: Command,
    request: &Start,
    state: &Mutex<State>,
    secrets: &[String],
    mut instructions: mpsc::Receiver<Instruction>,
    home: Option<&Path>,
) -> Result<&'static str, RelayError> {
    let mut process = WorkerProcess::spawn(command)?;
    let mut lines = process.output();
    let mut input = process.child.stdin.take().expect("worker stdin is piped");
    if let Some(requested) = &request.subscription_model {
        pin_claude_model(&mut input, &mut lines, requested, state, home).await?;
    }
    let user_message = |text: &str| json!({"type":"user","message":{"role":"user","content":text},"parent_tool_use_id":null,"session_id":""});
    let task = task_text(request.task.trim(), secrets);
    let task = if request.mode == Mode::Workflow {
        format!(
            "Run this task as a Claude Code workflow using your Workflow tool. If the tool is unavailable, explain that and stop. Objective:\n{task}"
        )
    } else {
        task
    };
    write_rpc(&mut input, user_message(&task)).await?;
    let mut used_workflow = false;
    let mut pending = 1usize;
    // The error of the latest finished turn, cleared by a later successful turn.
    let mut turn_failure: Option<String> = None;
    while pending > 0 {
        let line = tokio::select! {
            Some(message) = instructions.recv() => {
                if message.reply.is_closed() { continue; }
                write_rpc(&mut input, user_message(&message.text)).await?;
                pending += 1;
                state.lock().unwrap().record("user", &message.text);
                let _ = message.reply.send(Ok(json!({"accepted":true})));
                continue;
            }
            line = lines.next_line() => line?,
        };
        let line = line.ok_or("Claude Code closed before returning a result.")?;
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let mut state = state.lock().unwrap();
        if let Some(id) = event["session_id"].as_str() {
            state.native_session = Some(clean(id, secrets));
        }
        if let Some(kind) = event["type"].as_str() {
            state.progress = clean(kind, secrets);
        }
        match event["type"].as_str() {
            Some("assistant") => {
                // Subagents may run other models by design; the worker's own turns may not.
                if event["parent_tool_use_id"].is_null()
                    && let Some(model) = crate::claude_models::answering_model(&event["message"])
                {
                    state.models.answered(&clean(model, secrets));
                }
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        used_workflow |= block["name"] == "Workflow";
                    }
                    if block["type"] == "text"
                        && let Some(text) = block["text"].as_str()
                    {
                        state.record("assistant", &clean(text, secrets));
                    }
                }
            }
            Some("result") => {
                // An error turn (overload, max turns, execution error) ends only that turn.
                // The process stays up so a session can be steered on.
                turn_failure = turn_error(&event, secrets);
                state.error = turn_failure.clone();
                if turn_failure.is_none()
                    && let Some(text) = event["result"].as_str()
                {
                    state.result = Some(clean(text, secrets));
                }
                pending -= 1;
            }
            _ => {}
        }
        state.can_steer = pending > 0;
    }
    drop(input);
    // The job ends with its last turn's error, whatever its mode. A session stays
    // steerable while turns are pending; once the last turn errors, nothing is left to steer.
    if let Some(error) = turn_failure {
        return Err(error.into());
    }
    if request.runtime == Runtime::Claude {
        request.claude_contract()?.check_workflow(used_workflow)?;
    }
    // Closing input lets the client flush its final session state before leaving the process group.
    if let Some(status) = process.wait_with_timeout(Duration::from_secs(5)).await {
        let status = status?;
        if !status.success() {
            return Err("Claude Code exited with an error after its result.".into());
        }
    }
    Ok("completed")
}

async fn run_codex(
    command: Command,
    request: &Start,
    state: &Mutex<State>,
    secrets: &[String],
    mut instructions: mpsc::Receiver<Instruction>,
) -> Result<&'static str, RelayError> {
    let mut process = WorkerProcess::spawn(command)?;
    let mut lines = process.output();
    let mut input = process
        .child
        .stdin
        .take()
        .expect("app-server stdin is piped");
    rpc(
        &mut input,
        &mut lines,
        1,
        "initialize",
        json!({"clientInfo":{"name":"ox-worker","version":crate::VERSION}}),
    )
    .await?;
    write_rpc(&mut input, json!({"method":"initialized"})).await?;
    if request.model.is_none() {
        let account = rpc(
            &mut input,
            &mut lines,
            7,
            "account/read",
            json!({"refreshToken":false}),
        )
        .await?;
        if account["account"]["type"] != "chatgpt" {
            return Err(
                "Codex did not confirm a ChatGPT sign-in. Run ox login chatgpt on this host."
                    .into(),
            );
        }
        if let Some(requested) = request.subscription_model.as_deref() {
            let mut offered = Vec::new();
            let mut cursor: Option<String> = None;
            for rpc_id in 8u64..24 {
                let page = rpc(
                    &mut input,
                    &mut lines,
                    rpc_id,
                    "model/list",
                    json!({"modelProvider":"openai","limit":100,"cursor":cursor}),
                )
                .await?;
                if let Some(data) = page["data"].as_array() {
                    for entry in data {
                        if let Some(id) = entry["model"]
                            .as_str()
                            .or_else(|| entry["id"].as_str())
                            .filter(|s| !s.is_empty())
                        {
                            offered.push(id.to_owned());
                        }
                    }
                }
                cursor = page["nextCursor"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
            if !offered.iter().any(|id| id == requested) {
                return Err(if offered.is_empty() {
                    format!(
                        "Codex did not advertise subscription model \"{requested}\". Nothing was run."
                    )
                } else {
                    format!(
                        "Codex did not advertise subscription model \"{requested}\". Nothing was run. Choose one of: {}.",
                        offered.join(", ")
                    )
                }
                .into());
            }
            state.lock().unwrap().models.pinned = Some(clean(requested, secrets));
        }
    }
    let requested_model = request
        .model
        .as_deref()
        .or(request.subscription_model.as_deref());
    let session = rpc(
        &mut input,
        &mut lines,
        2,
        "thread/start",
        json!({"model":requested_model,"sandbox":request.sandbox(),"approvalPolicy":"never"}),
    )
    .await?;
    let thread = session["thread"]["id"]
        .as_str()
        .ok_or("Codex returned no worker session ID.")?;
    state.lock().unwrap().native_session = Some(clean(thread, secrets));
    // Codex reports the model the thread runs; nothing is pinned to compare it with.
    if let Some(model) = session["model"].as_str().filter(|m| !m.is_empty()) {
        state
            .lock()
            .unwrap()
            .models
            .answered(&clean(model, secrets));
    }
    let task = task_text(request.task.trim(), secrets);
    let (method, params) = if request.mode == Mode::Goal {
        (
            "thread/goal/set",
            json!({"threadId":thread,"objective":task,"status":"active"}),
        )
    } else {
        (
            "turn/start",
            json!({"threadId":thread,"input":[{"type":"text","text":task}]}),
        )
    };
    // Consume notifications and replies on the same loop, including ones arriving before the start reply.
    write_rpc(&mut input, json!({"id":3,"method":method,"params":params})).await?;
    let mut turn = None::<String>;
    let mut terminal = None;
    let mut seq = 3u64;
    let mut sending = BTreeMap::<u64, Instruction>::new();
    let mut awaiting_start = true;
    let start_timeout = tokio::time::sleep(RPC_TIMEOUT);
    tokio::pin!(start_timeout);
    let status = loop {
        let line = tokio::select! {
            _ = &mut start_timeout, if awaiting_start => return Err(format!("Codex did not answer {method}.").into()),
            Some(message) = instructions.recv() => {
                if message.reply.is_closed() { continue; }
                let Some(active) = turn.as_ref() else {
                    let _ = message.reply.send(Err("The worker turn has ended.".into()));
                    continue;
                };
                seq += 1;
                let params = json!({"threadId":thread, "expectedTurnId":active, "input":[{"type":"text", "text":message.text}]});
                write_rpc(&mut input, json!({"id":seq, "method":"turn/steer", "params":params})).await?;
                sending.insert(seq, message);
                continue;
            }
            line = lines.next_line() => line?,
        };
        let line = line.ok_or("Codex closed before the worker finished.")?;
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        deny_approval(&mut input, &event).await?;
        if event.get("method").is_none()
            && let Some(id) = event["id"].as_u64()
        {
            if id == 3 {
                if event.get("error").is_some() {
                    return Err(format!("Codex rejected {method}.").into());
                }
                awaiting_start = false;
            }
            if let Some(message) = sending.remove(&id) {
                let accepted = if event.get("result").is_some() {
                    state.lock().unwrap().record("user", &message.text);
                    Ok(json!({"accepted":true}))
                } else {
                    Err("Codex rejected the instruction for this worker turn.".into())
                };
                let _ = message.reply.send(accepted);
            }
            continue;
        }
        let p = &event["params"];
        if p["threadId"].as_str() != Some(thread) {
            continue;
        }
        let mut state = state.lock().unwrap();
        match event["method"].as_str() {
            Some("turn/started") => {
                turn = p["turn"]["id"].as_str().map(str::to_owned);
                state.can_steer = turn.is_some();
                state.progress = "Working".into();
            }
            Some("turn/completed") => {
                turn = None;
                state.can_steer = false;
                if p["turn"]["status"] == "failed" {
                    return Err("The Codex worker turn failed.".into());
                }
                if request.mode != Mode::Goal {
                    terminal = Some("completed");
                }
            }
            Some("thread/goal/updated") => {
                let status = p["goal"]["status"].as_str().unwrap_or("active");
                state.progress = format!("Goal {status}");
                terminal = match status {
                    "complete" => Some("completed"),
                    "blocked" | "paused" | "usageLimited" | "budgetLimited" => Some("stopped"),
                    _ => None,
                };
            }
            Some("item/completed") => {
                let item = &p["item"];
                if item["type"] == "agentMessage"
                    && let Some(text) = item["text"].as_str()
                {
                    let text = clean(text, secrets);
                    state.record("assistant", &text);
                    state.result = Some(text);
                } else if let Some(name) = item["type"]
                    .as_str()
                    .filter(|n| !matches!(*n, "reasoning" | "userMessage"))
                {
                    state.record("tool", &clean(name, secrets));
                }
            }
            _ => {}
        }
        if turn.is_none()
            && let Some(status) = terminal
        {
            break status;
        }
    };
    // Closing input lets the app-server flush its final session state before the
    // process group is killed on drop. Wait briefly, clearing `group` if reaped.
    drop(input);
    let _ = process.wait_with_timeout(CODEX_FLUSH_GRACE).await;
    Ok(status)
}

async fn run_antigravity(
    command: Command,
    request: &Start,
    state: &Mutex<State>,
    secrets: &[String],
    mut instructions: mpsc::Receiver<Instruction>,
) -> Result<&'static str, RelayError> {
    let cwd = state.lock().unwrap().checkout.clone();
    let writes = request.writes().unwrap_or(false);
    let mut process = WorkerProcess::spawn(command)?;
    let mut input = process
        .child
        .stdin
        .take()
        .ok_or("Antigravity stdin unavailable")?;
    let mut lines = BoundedLines::new(
        process
            .child
            .stdout
            .take()
            .ok_or("Antigravity stdout unavailable")?,
        stdout_line_limit(MAX_STDOUT_LINE_BYTES),
    );
    let mut next_id = 1u64;
    let acp_rpc = |id: u64, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let init = acp_call(
        &mut input,
        &mut lines,
        acp_rpc(
            next_id,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name":"ox","title":"OX","version":crate::VERSION}
            }),
        ),
        next_id,
        "initialize",
    )
    .await?;
    next_id += 1;
    if init["protocolVersion"].as_u64() != Some(1) {
        return Err("Antigravity did not negotiate ACP protocol version 1.".into());
    }
    let opened = acp_call(
        &mut input,
        &mut lines,
        acp_rpc(
            next_id,
            "session/new",
            json!({"cwd": cwd, "mcpServers": []}),
        ),
        next_id,
        "session/new",
    )
    .await?;
    next_id += 1;
    let session_id = opened["sessionId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or("Antigravity returned no session ID.")?
        .to_owned();
    let mode_value = if writes { "accept-edits" } else { "plan" };
    if let Some((method, params)) = acp_set_option(
        &opened,
        &session_id,
        "mode",
        mode_value,
        "session/set_mode",
        "modeId",
    ) {
        acp_call(
            &mut input,
            &mut lines,
            acp_rpc(next_id, method, params),
            next_id,
            method,
        )
        .await?;
        next_id += 1;
    }
    let mut active_model = acp_current_model(&opened);
    if let Some(requested) = request.subscription_model.as_deref() {
        if !acp_matches_model(&opened, requested) {
            let Some((method, params)) = acp_set_model_option(&opened, &session_id, requested)
            else {
                return Err(format!(
                    "Antigravity did not advertise the requested model \"{requested}\". Nothing was run."
                )
                .into());
            };
            let updated = acp_call(
                &mut input,
                &mut lines,
                acp_rpc(next_id, method, params),
                next_id,
                method,
            )
            .await?;
            next_id += 1;
            if (updated.get("configOptions").is_some() || updated.get("models").is_some())
                && !acp_matches_model(&updated, requested)
            {
                return Err(format!(
                    "Antigravity did not confirm the requested model \"{requested}\". Nothing was run."
                )
                .into());
            }
        }
        active_model = Some(requested.to_owned());
        state.lock().unwrap().models.pinned = Some(requested.to_owned());
    }
    {
        let mut s = state.lock().unwrap();
        s.native_session = Some(session_id.clone());
        s.can_steer = true;
        s.progress = "Working".into();
        if let Some(model) = request
            .subscription_model
            .clone()
            .or_else(|| active_model.clone())
        {
            s.model = model;
        }
    }
    let prompt_text = if request.mode == Mode::Goal {
        format!("/goal {}", request.task.trim())
    } else {
        request.task.trim().to_owned()
    };
    let mut in_flight = std::collections::HashSet::new();
    let prompt_id = next_id;
    next_id += 1;
    in_flight.insert(prompt_id);
    write_rpc(
        &mut input,
        acp_rpc(
            prompt_id,
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type":"text","text": task_text(&prompt_text, secrets)}]}),
        ),
    )
    .await?;
    let mut answer = String::new();
    let status = loop {
        tokio::select! {
            Some(instruction) = instructions.recv() => {
                if instruction.reply.is_closed() { continue; }
                let id = next_id;
                next_id += 1;
                in_flight.insert(id);
                let send = write_rpc(
                    &mut input,
                    acp_rpc(
                        id,
                        "session/prompt",
                        json!({"sessionId": session_id, "prompt": [{"type":"text","text": instruction.text}]}),
                    ),
                )
                .await;
                let reply = match send {
                    Ok(()) => {
                        state.lock().unwrap().record("user", &instruction.text);
                        Ok(json!({"status": "steered"}))
                    }
                    Err(e) => {
                        in_flight.remove(&id);
                        Err(e.to_string())
                    }
                };
                let _ = instruction.reply.send(reply);
            }
            line = lines.next_line() => {
                let Some(line) = line? else {
                    return Err("Antigravity exited before finishing the worker task.".into());
                };
                let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(method) = event["method"].as_str() {
                    if method == "session/update" {
                        let update = &event["params"]["update"];
                        match update["sessionUpdate"].as_str() {
                            Some("agent_message_chunk") => {
                                if let Some(text) = update["content"]["text"].as_str() {
                                    // Bound accumulated reply memory while leaving ample headroom
                                    // for leading whitespace and secret redaction before `clean()`.
                                    let max_buf = MAX_TEXT.saturating_mul(4);
                                    if answer.len() < max_buf {
                                        let room = max_buf - answer.len();
                                        let end = text.floor_char_boundary(room);
                                        answer.push_str(&text[..end]);
                                    }
                                }
                            }
                            Some("tool_call" | "tool_call_update") => {
                                if let Some(title) = update["title"].as_str() {
                                    state.lock().unwrap().progress = clean(title, secrets);
                                }
                            }
                            Some("config_option_update" | "current_model_update") => {
                                if let Some(requested) = request.subscription_model.as_deref()
                                    && acp_matches_model(update, requested)
                                {
                                    active_model = Some(requested.to_owned());
                                } else if let Some(model) = acp_current_model(update) {
                                    active_model = Some(model);
                                }
                            }
                            _ => {}
                        }
                    } else if method == "session/request_permission"
                        && let Some(req_id) = event.get("id")
                    {
                        let choice = event["params"]["options"].as_array().and_then(|opts| {
                            if writes {
                                opts.iter()
                                    .find(|o| o["kind"].as_str() == Some("allow_once"))
                                    .or_else(|| {
                                        opts.iter()
                                            .find(|o| o["kind"].as_str() == Some("allow_always"))
                                    })
                            } else {
                                opts.iter()
                                    .find(|o| o["kind"].as_str() == Some("reject_once"))
                                    .or_else(|| {
                                        opts.iter()
                                            .find(|o| o["kind"].as_str() == Some("reject_always"))
                                    })
                            }
                            .and_then(|o| o["optionId"].as_str().map(str::to_owned))
                        });
                        let outcome = match choice {
                            Some(option_id) => json!({"outcome":"selected","optionId":option_id}),
                            None => json!({"outcome":"cancelled"}),
                        };
                        write_rpc(&mut input, json!({"jsonrpc":"2.0","id":req_id,"result":{"outcome":outcome}})).await?;
                    } else if let Some(req_id) = event.get("id") {
                        write_rpc(&mut input, json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32601,"message":"Method not found"}})).await?;
                    }
                    continue;
                }
                if let Some(reply_id) = event["id"].as_u64()
                    && in_flight.remove(&reply_id)
                {
                    if let Some(error) = event.get("error") {
                        let msg = error["message"].as_str().unwrap_or("Antigravity worker failed.");
                        return Err(clean(msg, secrets).into());
                    }
                    if in_flight.is_empty() {
                        let stop = event["result"]["stopReason"].as_str().unwrap_or("");
                        if stop == "refusal" {
                            return Err("Antigravity refused the worker request.".into());
                        }
                        if !answer.trim().is_empty() {
                            let cleaned = clean(answer.trim(), secrets);
                            let mut s = state.lock().unwrap();
                            s.record("assistant", &cleaned);
                            s.result = Some(cleaned);
                        }
                        if let Some(model) = active_model.as_deref() {
                            state.lock().unwrap().models.answered(model);
                        }
                        break if stop == "cancelled" { "cancelled" } else { "completed" };
                    }
                }
            }
        }
    };
    drop(input);
    let _ = process.wait_with_timeout(CODEX_FLUSH_GRACE).await;
    Ok(status)
}

async fn acp_call(
    input: &mut ChildStdin,
    lines: &mut BoundedLines<ChildStdout>,
    frame: Value,
    id: u64,
    method: &str,
) -> Result<Value, RelayError> {
    write_rpc(input, frame).await?;
    tokio::time::timeout(RPC_TIMEOUT, async {
        while let Some(line) = lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            if event["id"] == id && event.get("method").is_none() {
                if let Some(result) = event.get("result") {
                    return Ok(result.clone());
                }
                let msg = event["error"]["message"]
                    .as_str()
                    .unwrap_or("Antigravity rejected the request.");
                return Err(format!("Antigravity {method} failed: {msg}").into());
            }
            if event.get("method").is_some()
                && let Some(req_id) = event.get("id")
            {
                write_rpc(
                    input,
                    json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32601,"message":"Method not found"}}),
                )
                .await?;
            }
        }
        Err(format!("Antigravity exited during {method}.").into())
    })
    .await
    .map_err(|_| format!("Antigravity did not answer {method}."))?
}

fn acp_set_option(
    payload: &Value,
    session_id: &str,
    category: &str,
    value: &str,
    legacy_method: &'static str,
    legacy_field: &'static str,
) -> Option<(&'static str, Value)> {
    if let Some(options) = payload["configOptions"].as_array() {
        for opt in options {
            if (opt["category"] == category || opt["id"] == category)
                && let Some(config_id) = opt["id"].as_str()
                && opt["options"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|entry| entry["value"] == value))
            {
                return Some((
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": config_id, "value": value}),
                ));
            }
        }
    }
    Some((
        legacy_method,
        json!({"sessionId": session_id, (legacy_field): value}),
    ))
}

fn acp_set_model_option(
    payload: &Value,
    session_id: &str,
    model: &str,
) -> Option<(&'static str, Value)> {
    let config_id = payload["configOptions"].as_array().and_then(|options| {
        options.iter().find_map(|opt| {
            (opt["category"] == "model" || opt["id"] == "model")
                .then(|| opt["id"].as_str())
                .flatten()
        })
    });
    let in_config = payload["configOptions"].as_array().is_some_and(|options| {
        options.iter().any(|opt| {
            (opt["category"] == "model" || opt["id"] == "model")
                && opt["options"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|entry| entry["value"] == model))
        })
    });
    let in_legacy = payload["models"]["availableModels"]
        .as_array()
        .is_some_and(|list| list.iter().any(|entry| entry["modelId"] == model));
    if !in_config && !in_legacy {
        return None;
    }
    if let Some(config_id) = config_id {
        Some((
            "session/set_config_option",
            json!({"sessionId": session_id, "configId": config_id, "value": model}),
        ))
    } else {
        Some((
            "session/set_model",
            json!({"sessionId": session_id, "modelId": model}),
        ))
    }
}

fn acp_current_model(payload: &Value) -> Option<String> {
    payload["configOptions"]
        .as_array()
        .and_then(|options| {
            options.iter().find_map(|opt| {
                (opt["category"] == "model" || opt["id"] == "model")
                    .then(|| opt["currentValue"].as_str())
                    .flatten()
            })
        })
        .or_else(|| payload["models"]["currentModelId"].as_str())
        .or_else(|| payload["currentModelId"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn acp_matches_model(payload: &Value, requested: &str) -> bool {
    if let Some(config_model) = payload["configOptions"].as_array().and_then(|options| {
        options.iter().find_map(|opt| {
            (opt["category"] == "model" || opt["id"] == "model")
                .then(|| opt["currentValue"].as_str())
                .flatten()
        })
    }) {
        if config_model == requested {
            return true;
        }
        let effort = payload["configOptions"].as_array().and_then(|options| {
            options.iter().find_map(|opt| {
                (opt["category"] == "thought_level" || opt["id"] == "thought_level")
                    .then(|| opt["currentValue"].as_str())
                    .flatten()
            })
        });
        return effort.is_some_and(|effort| format!("{config_model}-{effort}") == requested);
    }
    payload["models"]["currentModelId"].as_str() == Some(requested)
}

async fn rpc(
    input: &mut ChildStdin,
    lines: &mut BoundedLines<ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, RelayError> {
    write_rpc(input, json!({"id":id,"method":method,"params":params})).await?;
    tokio::time::timeout(RPC_TIMEOUT, async {
        while let Some(line) = lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            if event["id"] == id && event.get("method").is_none() {
                return event.get("result").cloned().ok_or_else(|| format!("Codex rejected {method}. Check the installed Codex version and account settings.").into());
            }
            deny_approval(input, &event).await?;
        }
        Err(format!("Codex exited during {method}.").into())
    }).await.map_err(|_| format!("Codex did not answer {method}."))?
}

async fn deny_approval(input: &mut ChildStdin, event: &Value) -> Result<(), RelayError> {
    if event.get("method").is_some()
        && let Some(id) = event.get("id")
    {
        write_rpc(input, json!({"id":id,"error":{"code":-32000,"message":"Worker has no interactive approval channel"}})).await?;
    }
    Ok(())
}

async fn write_rpc(input: &mut ChildStdin, event: Value) -> Result<(), RelayError> {
    input.write_all(event.to_string().as_bytes()).await?;
    input.write_all(b"\n").await?;
    input.flush().await?;
    Ok(())
}

/// The cleaned error of a stream-json `result` event that ended its turn in failure.
fn turn_error(event: &Value, secrets: &[String]) -> Option<String> {
    if event["is_error"] != true {
        return None;
    }
    let text = |value: &Value| {
        value
            .as_str()
            .or_else(|| value["message"].as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let message = text(&event["result"])
        .or_else(|| {
            let errors: Vec<String> = event["errors"]
                .as_array()?
                .iter()
                .filter_map(text)
                .collect();
            (!errors.is_empty()).then(|| errors.join("; "))
        })
        .unwrap_or_else(|| "Claude Code reported a worker error.".to_owned());
    Some(clean(&message, secrets))
}

fn clean(text: &str, secrets: &[String]) -> String {
    let text = crate::upstream::redact(text, secrets);
    text[..text.floor_char_boundary(MAX_TEXT)].to_owned()
}

/// The task a runtime receives. Validation already bounds it, and only redaction
/// belongs here: the retained-text cut is for history, not for the work itself.
fn task_text(text: &str, secrets: &[String]) -> String {
    crate::upstream::redact(text, secrets).into_owned()
}

#[cfg(test)]
mod turn_error_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn successful_result_is_not_an_error() {
        let event = json!({"type":"result","is_error":false,"result":"done"});
        assert_eq!(turn_error(&event, &[]), None);
    }

    #[test]
    fn error_result_uses_its_text_and_redacts_secrets() {
        let event =
            json!({"type":"result","is_error":true,"result":"overloaded for key sk-test-123"});
        let secrets = vec!["sk-test-123".to_owned()];
        let error = turn_error(&event, &secrets).unwrap();
        assert!(error.starts_with("overloaded"));
        assert!(!error.contains("sk-test-123"));
    }

    #[test]
    fn error_result_falls_back_to_its_errors_then_a_default() {
        let event = json!({"type":"result","subtype":"error_during_execution","is_error":true,
            "errors":["tool crashed", {"message":"retry later"}]});
        assert_eq!(
            turn_error(&event, &[]).as_deref(),
            Some("tool crashed; retry later")
        );
        let bare = json!({"type":"result","is_error":true,"result":"  "});
        assert_eq!(
            turn_error(&bare, &[]).as_deref(),
            Some("Claude Code reported a worker error.")
        );
    }
}

#[cfg(test)]
mod worker_contract_tests {
    use super::*;
    use serde_json::json;

    fn start(value: Value) -> Start {
        serde_json::from_value(value).unwrap()
    }

    fn args_of(command: &Command) -> Vec<String> {
        command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> &'a str {
        let index = args.iter().position(|arg| arg == flag).expect(flag);
        &args[index + 1]
    }

    #[test]
    fn write_claude_workers_get_bash_with_or_without_a_sandbox() {
        let request = start(json!({
            "runtime": "claude", "mode": "session", "task": "fix it",
            "model": "fixture", "permission_mode": "write"
        }));
        let command = request.command(Path::new("/"), Path::new("/")).unwrap();
        let args = args_of(&command);
        assert_eq!(value_after(&args, "--permission-mode"), "acceptEdits");
        // The shell does not depend on the sandbox: Claude Code runs it sandboxed
        // where it can and otherwise unsandboxed, as in a terminal.
        assert_eq!(value_after(&args, "--tools"), "default");
        assert_eq!(value_after(&args, "--allowedTools"), "Read,Glob,Grep,Bash");
        let settings = value_after(&args, "--settings");
        assert_eq!(
            serde_json::from_str::<Value>(settings).unwrap(),
            crate::clients::claude_sandbox_document()
        );

        let read = start(json!({
            "runtime": "claude", "mode": "session", "task": "look",
            "model": "fixture", "permission_mode": "read"
        }));
        let args = args_of(&read.command(Path::new("/"), Path::new("/")).unwrap());
        assert_eq!(value_after(&args, "--tools"), "Read,Glob,Grep,Workflow");
        assert_eq!(
            value_after(&args, "--disallowedTools"),
            "Bash,Edit,Write,MultiEdit,NotebookEdit"
        );
        assert!(!args.iter().any(|arg| arg == "--settings"));
    }

    /// A fake Codex app-server that answers the RPCs, reports the turn as completed,
    /// and only writes its marker after stdin closes, as a client flushing state would.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_worker_gets_a_flush_window_after_turn_completed() {
        const SCRIPT: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"thread/start"'*) printf '%s\n' '{"id":2,"result":{"thread":{"id":"thread-1"}}}' ;;
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":3,"result":{}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"turn-1","status":"completed"}}}' ;;
  esac
done
printf flushed > "$MARKER"
"#;
        let marker = std::env::temp_dir().join(format!("ox-codex-flush-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let mut command = Command::new("sh");
        command
            .args(["-c", SCRIPT])
            .env("MARKER", &marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let request = start(json!({
            "runtime": "codex", "mode": "session", "task": "say hi", "model": "fixture"
        }));
        let state = Mutex::new(State {
            checkout: ".".into(),
            runtime: Runtime::Codex,
            mode: Mode::Session,
            can_steer: false,
            messages: VecDeque::new(),
            status: "running",
            native_session: None,
            progress: String::new(),
            result: None,
            error: None,
            model: "fixture".into(),
            started: std::time::Instant::now(),
            max_minutes: None,
            warning: None,
            models: Models::default(),
        });
        let (_instructions, receiver) = mpsc::channel::<Instruction>(1);
        let status = run_codex(command, &request, &state, &[], receiver)
            .await
            .expect("the scripted turn completes");
        assert_eq!(status, "completed");
        // The worker was not killed the moment turn/completed arrived.
        assert_eq!(
            std::fs::read_to_string(&marker).ok().as_deref(),
            Some("flushed")
        );
        let _ = std::fs::remove_file(&marker);
    }

    /// A session whose last turn errors ends failed with that error, not "completed".
    #[cfg(unix)]
    #[tokio::test]
    async fn session_whose_last_turn_errors_ends_failed() {
        const SCRIPT: &str = r#"
read -r _line
printf '%s\n' '{"type":"result","is_error":true,"result":"overloaded right now"}'
"#;
        let mut command = Command::new("sh");
        command
            .args(["-c", SCRIPT])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let request = start(json!({
            "runtime": "claude", "mode": "session", "task": "say hi", "model": "fixture"
        }));
        let state = Mutex::new(State {
            checkout: ".".into(),
            runtime: Runtime::Claude,
            mode: Mode::Session,
            can_steer: false,
            messages: VecDeque::new(),
            status: "running",
            native_session: None,
            progress: String::new(),
            result: None,
            error: None,
            model: "fixture".into(),
            started: std::time::Instant::now(),
            max_minutes: None,
            warning: None,
            models: Models::default(),
        });
        let (_instructions, receiver) = mpsc::channel::<Instruction>(1);
        let error = run_claude(command, &request, &state, &[], receiver, None)
            .await
            .expect_err("an errored last turn fails the session");
        assert!(error.to_string().contains("overloaded right now"));
    }

    /// A scripted stock Claude Code: it reports a subscription picker at initialization,
    /// marks any user message it receives, and answers as `$ANSWER`.
    #[cfg(unix)]
    fn scripted_claude(marker: &Path, answer: &str) -> Command {
        const SCRIPT: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*)
      printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ox-pin-model","response":{"claude_code_version":"2.1.332","account":{"apiProvider":"firstParty","subscriptionType":"pro"},"models":[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"},{"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable 5.2"}]}}}' ;;
    *'"type":"user"'*)
      printf user > "$MARKER"
      printf '%s\n' "{\"type\":\"assistant\",\"session_id\":\"s\",\"parent_tool_use_id\":null,\"message\":{\"model\":\"$ANSWER\",\"content\":[{\"type\":\"text\",\"text\":\"reviewed\"}]}}"
      printf '%s\n' '{"type":"assistant","session_id":"s","parent_tool_use_id":"tool-1","message":{"model":"claude-haiku-5-5","content":[]}}'
      printf '%s\n' '{"type":"result","is_error":false,"session_id":"s","result":"reviewed"}' ;;
  esac
done
"#;
        let mut command = Command::new("sh");
        command
            .args(["-c", SCRIPT])
            .env("MARKER", marker)
            .env("ANSWER", answer)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        command
    }

    #[cfg(unix)]
    fn pinned_state(request: &Start) -> Mutex<State> {
        Mutex::new(State {
            checkout: ".".into(),
            runtime: Runtime::Claude,
            mode: Mode::Session,
            can_steer: false,
            messages: VecDeque::new(),
            status: "running",
            native_session: None,
            progress: String::new(),
            result: None,
            error: None,
            model: "Claude subscription".into(),
            started: std::time::Instant::now(),
            max_minutes: None,
            warning: None,
            models: Models::of(request),
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_standalone_worker_is_pinned_before_its_first_turn_and_confirmed_after() {
        let dir = tempfile_dir("pinned");
        let marker = dir.join("user");
        let request = start(json!({
            "runtime":"claude","mode":"session","task":"review","subscription_model":"fable"
        }));
        let state = pinned_state(&request);
        let (_instructions, receiver) = mpsc::channel::<Instruction>(1);
        let status = run_claude(
            scripted_claude(&marker, "claude-fable-5-2"),
            &request,
            &state,
            &[],
            receiver,
            None,
        )
        .await
        .expect("an offered model runs");
        assert_eq!(status, "completed");
        let report = state.lock().unwrap().summary(1);
        assert_eq!(report["billing"], "subscription");
        assert_eq!(report["requested_model"], "fable");
        assert_eq!(report["pinned_model"], "claude-fable-5-2");
        // The subagent's model is not the worker's.
        assert_eq!(report["actual_model"], "claude-fable-5-2");
        assert_eq!(report["also_answered"], json!([]));
        assert_eq!(report["model_state"], "confirmed");
        assert_eq!(report["model"], "Claude subscription", "legacy field kept");

        // Another model answering is reported, never silent.
        let state = pinned_state(&request);
        let (_instructions, receiver) = mpsc::channel::<Instruction>(1);
        run_claude(
            scripted_claude(&marker, "claude-opus-5-5"),
            &request,
            &state,
            &[],
            receiver,
            None,
        )
        .await
        .unwrap();
        let report = state.lock().unwrap().summary(1);
        assert_eq!(report["model_state"], "differs");
        assert!(
            report["model_warning"]
                .as_str()
                .unwrap()
                .contains("claude-opus-5-5 answered")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unoffered_model_ends_a_standalone_worker_before_any_user_message() {
        let dir = tempfile_dir("unoffered");
        let marker = dir.join("user");
        let request = start(json!({
            "runtime":"claude","mode":"session","task":"review","subscription_model":"claude-fable-9"
        }));
        let state = pinned_state(&request);
        let (_instructions, receiver) = mpsc::channel::<Instruction>(1);
        let error = run_claude(
            scripted_claude(&marker, "claude-fable-9"),
            &request,
            &state,
            &[],
            receiver,
            None,
        )
        .await
        .expect_err("an unoffered model is refused");
        let error = error.to_string();
        assert!(error.contains("does not offer claude-fable-9"), "{error}");
        assert!(error.contains("Nothing was started or billed"), "{error}");
        assert!(!marker.exists(), "the task never reached the stock client");
        assert_eq!(state.lock().unwrap().summary(1)["model_state"], "pending");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tempfile_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ox-pin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pending_job(writes: bool) -> Job {
        let (sender, _) = mpsc::channel(1);
        let task = tokio::spawn(std::future::pending::<()>());
        Job {
            sender,
            state: Arc::new(Mutex::new(State {
                checkout: ".".into(),
                runtime: Runtime::Codex,
                mode: Mode::Session,
                can_steer: false,
                messages: VecDeque::new(),
                status: "running",
                native_session: None,
                progress: String::new(),
                result: None,
                error: None,
                model: String::new(),
                started: std::time::Instant::now(),
                max_minutes: None,
                warning: None,
                models: Models::default(),
            })),
            task: task.abort_handle(),
            writes,
        }
    }

    #[tokio::test]
    async fn an_opt_in_cap_limits_workers_and_no_cap_does_not() {
        let mut jobs = Jobs::default();
        for id in 1..=4 {
            jobs.entries.insert(id, pending_job(false));
        }
        assert!(!jobs.slots_full(None), "no limit by default");
        assert!(!jobs.slots_full(Some(5)));
        assert!(jobs.slots_full(Some(4)));
    }

    #[tokio::test]
    async fn a_second_write_worker_gets_a_warning_and_a_read_worker_does_not() {
        let mut jobs = Jobs::default();
        assert!(jobs.write_overlap(true, Path::new(".")).is_none());
        jobs.entries.insert(1, pending_job(true));
        assert!(
            jobs.write_overlap(true, Path::new("."))
                .unwrap()
                .contains("git worktree")
        );
        assert!(jobs.write_overlap(false, Path::new(".")).is_none());
    }

    #[test]
    fn max_minutes_is_bounded() {
        let ok = |m: u32| {
            start(json!({"runtime":"claude","mode":"session","task":"x","max_minutes":m}))
                .validate()
        };
        assert!(ok(30).is_ok());
        assert!(ok(0).is_err());
        assert!(ok(100_000).is_err());
        assert_eq!(
            start(json!({"runtime":"claude","mode":"session","task":"x","max_minutes":5}))
                .host_start(&[])["max_minutes"],
            5
        );
    }

    #[test]
    fn antigravity_worker_validation_allows_session_goal_and_account_models() {
        assert_eq!(
            start(json!({
                "runtime": "antigravity", "mode": "goal", "task": "finish the checks",
                "subscription_model": "gemini-4-neon-high"
            }))
            .validate(),
            Ok(())
        );
        assert!(
            start(json!({
                "runtime": "antigravity", "mode": "session", "task": "x",
                "model": "openai/gpt-5"
            }))
            .validate()
            .is_err()
        );
        assert!(
            start(json!({
                "runtime": "antigravity", "mode": "workflow", "task": "x"
            }))
            .validate()
            .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn standalone_antigravity_acp_worker_pins_model_honors_permissions_and_completes() {
        const SCRIPT: &str = r#"
python3 -u -c '
import json, os, sys
expected_option = os.environ["EXPECT_OPTION"]
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "sessionId":"agy-s1",
            "configOptions":[
                {"id":"mode","category":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"},{"value":"accept-edits"}]},
                {"id":"model","category":"model","currentValue":"gemini-4-neon","options":[{"value":"gemini-4-neon"},{"value":"gemini-4-carbon"}]}
            ],
            "models":{"currentModelId":"gemini-4-neon-high","availableModels":[{"modelId":"gemini-4-neon-high"},{"modelId":"gemini-4-carbon-low"}]}
        }}), flush=True)
    elif m == "session/set_config_option":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"configOptions":[
            {"id":"model","category":"model","currentValue":"gemini-4-carbon","options":[{"value":"gemini-4-neon"},{"value":"gemini-4-carbon"}]},
            {"id":"thought_level","category":"thought_level","currentValue":"low","options":[{"value":"low"},{"value":"high"}]}
        ]}}), flush=True)
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0]["text"]
        assert prompt_text.startswith("/goal "), prompt_text
        print(json.dumps({"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{
            "sessionId":"agy-s1","toolCall":{"toolCallId":"t1","title":"Run shell"},
            "options":[{"optionId":"allow","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]
        }}), flush=True)
        perm_reply = json.loads(sys.stdin.readline())
        assert perm_reply["result"]["outcome"] == {"outcome":"selected","optionId":expected_option}, perm_reply
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"agy-s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Goal complete."}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
        break
'
"#;
        for (permission_mode, expected_option) in [("read", "deny"), ("write", "allow")] {
            let mut command = Command::new("sh");
            command
                .args(["-c", SCRIPT])
                .env("EXPECT_OPTION", expected_option)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .process_group(0);
            let request = start(json!({
                "runtime": "antigravity", "mode": "goal", "task": "verify the build",
                "permission_mode": permission_mode,
                "subscription_model": "gemini-4-carbon-low"
            }));
            let state = Mutex::new(State {
                checkout: ".".into(),
                runtime: Runtime::Antigravity,
                mode: Mode::Goal,
                can_steer: false,
                messages: VecDeque::new(),
                status: "running",
                native_session: None,
                progress: String::new(),
                result: None,
                error: None,
                model: "Google Antigravity".into(),
                started: std::time::Instant::now(),
                max_minutes: None,
                warning: None,
                models: Models::of(&request),
            });
            let (_tx, rx) = mpsc::channel::<Instruction>(1);
            let status = run_antigravity(command, &request, &state, &[], rx)
                .await
                .expect("antigravity ACP worker completes");
            assert_eq!(status, "completed");
            let s = state.lock().unwrap();
            assert_eq!(s.native_session.as_deref(), Some("agy-s1"));
            assert_eq!(s.result.as_deref(), Some("Goal complete."));
            let report = s.models.report(Runtime::Antigravity);
            assert_eq!(report["pinned_model"], "gemini-4-carbon-low");
            assert_eq!(report["actual_model"], "gemini-4-carbon-low");
            assert_eq!(report["model_state"], "confirmed");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_worker_env_strips_provider_credentials() {
        let mut command = Command::new("sh");
        super::super::antigravity::configure_env(&mut command);
        // Verify env_clear() drops non-allowlisted variables even if present in the parent env.
        command.args([
            "-c",
            r#"test -z "${OPENAI_API_KEY:-}" && test -z "${ANTHROPIC_API_KEY:-}" && test -z "${GEMINI_API_KEY:-}" && test -z "${OPENROUTER_API_KEY:-}""#,
        ]);
        let status = command.status().await.expect("check allowlisted env");
        assert!(status.success());
    }

    #[test]
    fn raised_task_text_message_and_retention_caps_work_as_expected() {
        assert_eq!(MAX_RETAINED, 128);
        assert_eq!(MAX_TEXT, 64 * 1024);

        let max_task = "a".repeat(128 * 1024);
        assert_eq!(
            start(json!({
                "runtime": "claude", "mode": "session", "task": max_task
            }))
            .validate(),
            Ok(())
        );
        let over_task = "a".repeat(128 * 1024 + 1);
        assert!(
            start(json!({
                "runtime": "claude", "mode": "session", "task": over_task
            }))
            .validate()
            .is_err()
        );

        let mut state = State {
            checkout: ".".into(),
            runtime: Runtime::Codex,
            mode: Mode::Session,
            can_steer: false,
            messages: VecDeque::new(),
            status: "running",
            native_session: None,
            progress: String::new(),
            result: None,
            error: None,
            model: String::new(),
            started: std::time::Instant::now(),
            max_minutes: None,
            warning: None,
            models: Models::default(),
        };
        state.record("assistant", &"b".repeat(16 * 1024 + 500));
        assert_eq!(state.messages[0]["text"].as_str().unwrap().len(), 16 * 1024);
    }

    #[test]
    fn a_task_accepted_at_the_raised_limit_reaches_the_runtime_whole() {
        let task = format!("{}END OF TASK", "a".repeat(100 * 1024));
        let delivered = task_text(&task, &[]);
        assert_eq!(delivered.len(), task.len());
        assert!(delivered.ends_with("END OF TASK"));
        let secrets = ["sk-test-123".to_owned()];
        let redacted = task_text("use sk-test-123 then finish", &secrets);
        assert_eq!(redacted, "use [redacted] then finish");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_worker_preserves_full_task_above_64k_and_redacts_secrets() {
        const SCRIPT: &str = r#"
python3 -u -c '
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    mid = msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"agy-large"}}), flush=True)
    elif m == "session/set_mode":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{}}), flush=True)
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0]["text"]
        assert len(prompt_text) > 64 * 1024, len(prompt_text)
        assert prompt_text.endswith("END_OF_AGY_TASK"), prompt_text[-64:]
        assert "sk-agy-secret" not in prompt_text
        assert "[redacted]" in prompt_text
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"agy-large","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Large task received."}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
        break
'
"#;
        let mut command = Command::new("sh");
        command
            .args(["-c", SCRIPT])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let long_task = format!(
            "use sk-agy-secret {}END_OF_AGY_TASK",
            "a".repeat(100 * 1024)
        );
        let request = start(json!({
            "runtime": "antigravity", "mode": "session", "task": long_task,
            "permission_mode": "read"
        }));
        assert_eq!(request.validate(), Ok(()));
        let state = Mutex::new(State {
            checkout: ".".into(),
            runtime: Runtime::Antigravity,
            mode: Mode::Session,
            can_steer: false,
            messages: VecDeque::new(),
            status: "running",
            native_session: None,
            progress: String::new(),
            result: None,
            error: None,
            model: "Google Antigravity".into(),
            started: std::time::Instant::now(),
            max_minutes: None,
            warning: None,
            models: Models::of(&request),
        });
        let secrets = vec!["sk-agy-secret".to_owned()];
        let (_tx, rx) = mpsc::channel::<Instruction>(1);
        let status = run_antigravity(command, &request, &state, &secrets, rx)
            .await
            .expect("antigravity ACP worker completes large task");
        assert_eq!(status, "completed");
        assert_eq!(
            state.lock().unwrap().result.as_deref(),
            Some("Large task received.")
        );
    }

    #[tokio::test]
    async fn worker_process_wait_clears_group_after_reaping() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                &format!(
                    "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; exit 0",
                    pid_file.display()
                ),
            ])
            .process_group(0);
        let mut process = WorkerProcess::spawn(command).unwrap();
        assert!(process.group.is_some());
        let status = process
            .wait_with_timeout(Duration::from_secs(5))
            .await
            .expect("process should exit within timeout")
            .expect("wait should succeed");
        assert!(status.success());
        assert!(
            process.group.is_none(),
            "reaped WorkerProcess must clear process group to avoid PID-reuse SIGKILL on drop"
        );
        #[cfg(unix)]
        {
            let grandchild_pid: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // Wait briefly for the kernel to finish tearing down the SIGKILLed descendant.
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if unsafe { libc::kill(grandchild_pid, 0) } == -1 {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "surviving descendant {grandchild_pid} must be killed before reaping leader"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    #[tokio::test]
    async fn bounded_lines_handles_lf_crlf_eof_cancel_safety_and_limit() {
        use tokio::io::AsyncWriteExt;

        // 1. LF, CRLF at exact limit, and EOF without trailing newline.
        let cursor = std::io::Cursor::new(b"abcde\r\nhello\nlast".to_vec());
        let mut lines = BoundedLines::new(cursor, Some(5));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("abcde"));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("hello"));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("last"));
        assert_eq!(lines.next_line().await.unwrap(), None);

        // 2. Oversized line fails with InvalidData without growing past the cap.
        let oversized = std::io::Cursor::new(vec![b'x'; 32]);
        let mut lines = BoundedLines::new(oversized, Some(8));
        let err = lines.next_line().await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains(STDOUT_LINE_LIMIT_ENV));
        assert!(lines.buf.is_empty());

        // 3. `None` (OX_WORKER_MAX_STDOUT_LINE_BYTES=0) disables the limit cleanly.
        assert_eq!(parse_stdout_line_limit(None, 64), Some(64));
        assert_eq!(parse_stdout_line_limit(Some("0"), 64), None);
        assert_eq!(parse_stdout_line_limit(Some("128"), 64), Some(128));
        assert_eq!(parse_stdout_line_limit(Some("not-a-number"), 64), Some(64));
        let mut unlimited = BoundedLines::new(std::io::Cursor::new(vec![b'y'; 32]), None);
        assert_eq!(
            unlimited.next_line().await.unwrap().as_deref(),
            Some("yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy")
        );

        // 4. Cancel-safety across tokio::select! preserves partial bytes mid-line.
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut lines = BoundedLines::new(reader, Some(64));
        writer.write_all(b"partial-").await.unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        tx.send(()).unwrap();
        tokio::select! {
            biased;
            _ = &mut rx => {}
            _ = lines.next_line() => unreachable!("no newline written yet"),
        }
        // Drive one poll so `partial-` is buffered, then cancel again before newline.
        let _ = tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await;
        writer.write_all(b"complete\n").await.unwrap();
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("partial-complete")
        );
    }
}
