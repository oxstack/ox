//! Adapt the bundled Oxa stdio worker to the host-owned session store.
use ox_desk_core::{
    host_protocol::{
        AskView, Scope, SessionOutcome, SessionResult, SessionView, Timeline, TimelineItem,
    },
    links::LinkEvent,
    runtime::{Access, Billing, RequestId, Runtime},
    store::{
        Profile, Store,
        opencode::{Command, Event},
    },
    transcript::item::{Content, Item},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use uuid::Uuid;

pub(super) fn open(
    scope: &Scope,
    state: &Path,
    host: &Path,
    config: &crate::runtime::RuntimeConfig,
    receive: impl Fn(LinkEvent) + Send + 'static,
) -> io::Result<Store> {
    let Billing::Api(alias) = &scope.route.billing else {
        return Err(io::Error::other("Oxa requires an OX API model."));
    };
    if !config.installed(Runtime::Oxa) {
        return Err(io::Error::other(
            "Update this host to a package that includes Oxa.",
        ));
    }
    let route_key = Sha256::digest(serde_json::to_vec(scope)?);
    let dir = state.join("oxa").join(format!("{route_key:x}"));
    DirBuilder::new().mode(0o700).recursive(true).create(&dir)?;
    let dir = dir.canonicalize()?;
    // Oxa binds a session's native history to its directory. A second engine's
    // sessions move into the host's own directory at the takeover, so they are
    // bound to that one from the start.
    let history = (state != host)
        .then(|| {
            io::Result::Ok(
                host.canonicalize()?
                    .join("oxa")
                    .join(format!("{route_key:x}")),
            )
        })
        .transpose()?;
    let (tx, commands) = mpsc::sync_channel(32);
    let (events, rx) = mpsc::channel();
    let forward = events.clone();
    thread::Builder::new()
        .name("ox-oxa-commands".into())
        .spawn(move || {
            for (key, command) in commands {
                if forward.send(Input::Command(key, command)).is_err() {
                    return;
                }
            }
            let _ = forward.send(Input::Shutdown);
        })?;
    let mut worker = Worker {
        dir,
        history,
        project: scope.project.clone(),
        alias: alias.clone(),
        config: config.clone(),
        sessions: HashMap::new(),
        events,
        generation: 0,
    };
    thread::Builder::new()
        .name("ox-oxa-route".into())
        .spawn(move || {
            let deliver = |event| receive(LinkEvent::OpenCode(event));
            match worker.catalog() {
                Ok(rows) => deliver(Event::Ready(rows)),
                Err(error) => {
                    deliver(Event::Closed(format!(
                        "Could not read Oxa sessions: {error}"
                    )));
                    return;
                }
            }
            for input in rx {
                match input {
                    Input::Command(key, command) => {
                        if let Err(error) = worker.command(&key, command, &deliver) {
                            complete(&deliver, key, Err(error.to_string()));
                        }
                    }
                    Input::Record(id, generation, record) => {
                        let Some(session) = worker.sessions.get_mut(&id) else {
                            continue;
                        };
                        if session
                            .process
                            .as_ref()
                            .is_none_or(|p| p.generation != generation)
                        {
                            continue;
                        }
                        let result =
                            record.and_then(|record| session.record(&worker.dir, record, &deliver));
                        if let Err(error) = result {
                            session.disconnect(&worker.dir, error.to_string(), &deliver);
                        }
                    }
                    Input::Shutdown => break,
                }
            }
        })?;
    let mut store = Store::open_opencode(
        Profile {
            project: scope.project.clone(),
            route: scope.route.clone(),
            provider: "oxa".into(),
        },
        tx,
    );
    store.use_preferences_in(config.desktop.clone());
    store.load_titles(&config.desktop.join("titles"));
    Ok(store)
}

enum Input {
    Command(String, Command),
    Record(Uuid, u64, io::Result<Value>),
    Shutdown,
}

struct Worker {
    dir: PathBuf,
    history: Option<PathBuf>,
    project: PathBuf,
    alias: String,
    config: crate::runtime::RuntimeConfig,
    sessions: HashMap<Uuid, Session>,
    events: mpsc::Sender<Input>,
    generation: u64,
}

impl Worker {
    fn catalog(&mut self) -> io::Result<Vec<SessionView>> {
        let mut rows = Vec::new();
        for file in fs::read_dir(&self.dir)? {
            let path = file?.path();
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<Uuid>().ok())
            else {
                continue;
            };
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let saved: Saved = serde_json::from_reader(fs::File::open(path)?)?;
            let session = Session::new(id, saved, true);
            rows.push(session.row());
            self.sessions.insert(id, session);
        }
        Ok(rows)
    }

    fn start(&mut self, id: Uuid) -> io::Result<&mut Session> {
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("Unknown Oxa session"))?;
        if session.process.is_none() {
            self.generation += 1;
            session.process = Some(Process::start(
                session,
                &self.dir,
                self.history.as_deref(),
                &self.project,
                &self.alias,
                &self.config,
                self.generation,
                self.events.clone(),
            )?);
        }
        Ok(session)
    }

    fn command(&mut self, key: &str, command: Command, deliver: &dyn Fn(Event)) -> io::Result<()> {
        match command {
            Command::Send {
                id,
                text,
                images,
                access,
                context,
            } => {
                if !images.is_empty() {
                    return Err(io::Error::other(
                        "The bundled Oxa worker accepts text prompts.",
                    ));
                }
                let new = id.is_none();
                let id = match id {
                    Some(id) => id.parse().map_err(io::Error::other)?,
                    None => {
                        let id = Uuid::new_v4();
                        let title = text
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .unwrap_or("New Oxa session")
                            .chars()
                            .take(100)
                            .collect();
                        self.sessions.insert(
                            id,
                            Session::new(
                                id,
                                Saved {
                                    title,
                                    access: access.unwrap_or(Access::Workspace),
                                    updated_at: super::now_unix(),
                                    result: None,
                                },
                                false,
                            ),
                        );
                        id
                    }
                };
                let session = self.start(id)?;
                if session.prompt.is_some() {
                    return Err(io::Error::other(
                        "Oxa is still accepting the previous message.",
                    ));
                }
                let source = context
                    .as_deref()
                    .and_then(|s| s.strip_prefix("<ox-context>\n"))
                    .and_then(ox_desk_core::session_message::Source::context);
                let prompt =
                    context.map_or_else(|| text.clone(), |context| format!("{text}\n\n{context}"));
                session.send(json!({
                    "type": "prompt", "id": key, "message": prompt, "literal": true,
                    "streamingBehavior": "steer",
                }))?;
                session.prompt = Some(Prompt {
                    source,
                    key: key.into(),
                    new,
                    text,
                });
            }
            Command::Select(id) => {
                let session = self.start(id.parse().map_err(io::Error::other)?)?;
                if session.history_loaded || session.active.is_some() {
                    session.publish(deliver);
                    complete(deliver, key.into(), Ok(None));
                } else {
                    session.history(key, false)?;
                }
            }
            Command::LoadOlder(id) => {
                let session = self.start(id.parse().map_err(io::Error::other)?)?;
                if session.before.is_some() {
                    session.history(key, true)?;
                } else {
                    complete(deliver, key.into(), Ok(None));
                }
            }
            Command::Stop(id, sequence) => {
                let session = self.start(id.parse().map_err(io::Error::other)?)?;
                if session.sequence != sequence || session.active.is_none() {
                    return Err(io::Error::other("This Oxa turn has already ended."));
                }
                if session.stop.is_some() {
                    return Err(io::Error::other("This Oxa turn is already stopping."));
                }
                session.send(json!({"type":"abort", "id":key}))?;
                session.stop = Some(key.into());
                // The worker's abort response waits for the turn, and a permission
                // dialog can keep the turn waiting even after abort was requested.
                let pending = std::mem::take(&mut session.asks);
                for (native, _) in pending.into_values() {
                    session.cancel_dialog(&native)?;
                }
                session.publish(deliver);
            }
            Command::Answer(id, request, token, choice) => {
                let session = self.start(id.parse().map_err(io::Error::other)?)?;
                let ask = session
                    .asks
                    .get(&request)
                    .filter(|(_, ask)| ask.token == token)
                    .ok_or_else(|| io::Error::other("The Oxa approval was already resolved."))?;
                if choice > 1 {
                    return Err(io::Error::other("Invalid Oxa approval decision."));
                }
                session.send(
                    json!({"type":"extension_ui_response", "id":ask.0, "confirmed":choice == 0}),
                )?;
                session.asks.remove(&request);
                session.publish(deliver);
                complete(deliver, key.into(), Ok(None));
            }
            Command::SetAccess(id, access) => {
                let session = self
                    .sessions
                    .get_mut(&id.parse::<Uuid>().map_err(io::Error::other)?)
                    .ok_or_else(|| io::Error::other("Unknown Oxa session"))?;
                native_access(access)?;
                if session.active.is_some() || session.prompt.is_some() {
                    return Err(io::Error::other(
                        "Wait for the Oxa turn to finish before changing permissions.",
                    ));
                }
                if let Some(process) = session.process.take() {
                    process.close()?;
                }
                let previous = std::mem::replace(&mut session.saved.access, access);
                if let Err(error) = session.persist(&self.dir) {
                    session.saved.access = previous;
                    return Err(error);
                }
                session.publish(deliver);
                complete(deliver, key.into(), Ok(None));
            }
            Command::End(id) => {
                let session = self
                    .sessions
                    .get_mut(&id.parse::<Uuid>().map_err(io::Error::other)?)
                    .ok_or_else(|| io::Error::other("Unknown Oxa session"))?;
                if let Some(process) = session.process.take() {
                    process.close()?;
                }
                if session.active.is_some() {
                    session.settle(SessionOutcome::Stopped);
                    session.persist(&self.dir)?;
                }
                session.finish_pending("The Oxa session ended.", deliver);
                session.publish(deliver);
                complete(deliver, key.into(), Ok(None));
            }
            Command::Reserve(..) | Command::AnswerQuestions(..) => {
                return Err(io::Error::other("This action is unavailable for Oxa."));
            }
        }
        Ok(())
    }
}

fn complete(deliver: &dyn Fn(Event), key: String, result: Result<Option<String>, String>) {
    deliver(Event::Finished { key, result });
}

fn native_access(access: Access) -> io::Result<&'static str> {
    match access {
        Access::ReadOnly => Ok("read"),
        Access::Workspace => Ok("workspace"),
        Access::Yolo => Ok("yolo"),
        _ => Err(io::Error::other("Unsupported Oxa permission mode.")),
    }
}

const OXA_FRAME_LIMIT: u64 = 64 * 1024 * 1024;
const OXA_EOF_GRACE: Duration = Duration::from_millis(250);
const OXA_TERM_GRACE: Duration = Duration::from_millis(250);

struct Process {
    child: Option<Child>,
    input: Option<BufWriter<ChildStdin>>,
    generation: u64,
}

impl Process {
    #[allow(clippy::too_many_arguments)]
    fn start(
        session: &Session,
        dir: &Path,
        history: Option<&Path>,
        project: &Path,
        alias: &str,
        config: &crate::runtime::RuntimeConfig,
        generation: u64,
        events: mpsc::Sender<Input>,
    ) -> io::Result<Self> {
        let access = native_access(session.saved.access)?;
        let mut child = std::process::Command::new(&config.ox)
            .arg("--ox-oxa-host-v1")
            .current_dir(project)
            .env("PATH", &config.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing Oxa output"))?;
        let mut process = Self {
            input: child.stdin.take().map(BufWriter::new),
            child: Some(child),
            generation,
        };
        let id = session.id;
        thread::Builder::new()
            .name("ox-oxa-output".into())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                let mut bytes = Vec::new();
                loop {
                    bytes.clear();
                    if bytes.capacity() > 256 * 1024 {
                        bytes.shrink_to(64 * 1024);
                    }
                    let record = match read_oxa_record(&mut reader, &mut bytes) {
                        Ok(Some(record)) => Ok(record),
                        Ok(None) => break,
                        Err(err) => Err(err),
                    };
                    let failed = record.is_err();
                    if events.send(Input::Record(id, generation, record)).is_err() || failed {
                        return;
                    }
                }
                let _ = events.send(Input::Record(
                    id,
                    generation,
                    Err(io::Error::other("The Oxa worker closed.")),
                ));
            })?;
        let mut launch = json!({
            "protocol":1, "stateDir":dir, "sessionId":id, "resume":session.persisted,
            "model":alias, "access":access,
        });
        if let Some(history) = history {
            launch["historyDir"] = json!(history);
        }
        process.write(launch)?;
        Ok(process)
    }

    fn write(&mut self, record: Value) -> io::Result<()> {
        let pipe = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("Missing Oxa input"))?;
        serde_json::to_writer(&mut *pipe, &record)?;
        pipe.write_all(b"\n")?;
        pipe.flush()
    }

    fn close(mut self) -> io::Result<()> {
        self.input.take();
        if let Some(child) = self.child.take() {
            // Reap off the route thread with bounded EOF -> SIGTERM -> SIGKILL
            // escalation so a hung worker or tool subprocess cannot stall the route.
            let _ = thread::Builder::new()
                .name("ox-oxa-reap".into())
                .spawn(move || reap_process_group(child));
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input.take();
        if let Some(child) = self.child.take() {
            // EOF withdraws the worker's authority and cancels pending dialogs.
            let _ = thread::Builder::new()
                .name("ox-oxa-reap".into())
                .spawn(move || reap_process_group(child));
        }
    }
}

fn read_oxa_record(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<Option<Value>> {
    let n = Read::by_ref(reader)
        .take(OXA_FRAME_LIMIT + 1)
        .read_until(b'\n', bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > OXA_FRAME_LIMIT {
        return Err(io::Error::other(
            "Oxa output exceeded the 64 MiB frame limit",
        ));
    }
    serde_json::from_slice(bytes)
        .map(Some)
        .map_err(io::Error::from)
}

fn reap_process_group(mut child: Child) {
    let pgid = child.id() as i32;
    // Keep the direct child unreaped through EOF grace, SIGTERM, and SIGKILL
    // so the process group ID cannot be recycled while descendants shut down,
    // and SIGTERM-ignoring descendants still receive SIGKILL even if the
    // supervisor exits first.
    thread::sleep(OXA_EOF_GRACE);
    if pgid > 0 {
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        thread::sleep(OXA_TERM_GRACE);
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Serialize, Deserialize)]
struct Saved {
    title: String,
    access: Access,
    updated_at: i64,
    result: Option<SessionResult>,
}

struct Prompt {
    source: Option<ox_desk_core::session_message::Source>,
    key: String,
    new: bool,
    text: String,
}

struct Session {
    id: Uuid,
    saved: Saved,
    persisted: bool,
    process: Option<Process>,
    prompt: Option<Prompt>,
    history_request: Option<(String, bool)>,
    stop: Option<String>,
    history_loaded: bool,
    before: Option<String>,
    timeline: Timeline,
    sequence: u64,
    active: Option<String>,
    reply: Option<String>,
    asks: HashMap<RequestId, (String, AskView)>,
    error: Option<String>,
}

impl Session {
    fn new(id: Uuid, saved: Saved, persisted: bool) -> Self {
        Self {
            id,
            saved,
            persisted,
            process: None,
            prompt: None,
            history_request: None,
            stop: None,
            history_loaded: false,
            before: None,
            timeline: Timeline::default(),
            sequence: 0,
            active: None,
            reply: None,
            asks: HashMap::new(),
            error: None,
        }
    }

    fn persist(&self, dir: &Path) -> io::Result<()> {
        let file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&file, &self.saved)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(format!("{}.json", self.id)))?;
        fs::File::open(dir)?.sync_all()
    }

    fn send(&mut self, record: Value) -> io::Result<()> {
        self.process
            .as_mut()
            .ok_or_else(|| io::Error::other("Oxa is offline"))?
            .write(record)
    }

    fn history(&mut self, key: &str, older: bool) -> io::Result<()> {
        if self.history_request.is_some() {
            return Err(io::Error::other("Oxa is already loading this transcript."));
        }
        let mut request = json!({"type":"get_history", "id":key, "limit":50});
        if older {
            request["before"] = json!(self.before);
        }
        self.send(request)?;
        self.history_request = Some((key.into(), older));
        Ok(())
    }

    fn row(&self) -> SessionView {
        let status = if !self.asks.is_empty() {
            "needs_input"
        } else if self.active.is_some() {
            "running"
        } else if self.error.is_some() {
            "failed"
        } else {
            "idle"
        };
        SessionView {
            id: self.id.to_string(),
            title: self.saved.title.clone(),
            parent: None,
            status: status.into(),
            updated_at: self.saved.updated_at,
            capabilities: Vec::new(),
            detail: json!({"owned":true, "access":self.saved.access, "last_result":self.saved.result}),
        }
    }

    fn publish(&mut self, deliver: &dyn Fn(Event)) {
        self.timeline.detail = json!({
            "active":self.active,
            "last_finished":self.saved.result.as_ref().map(|result| &result.turn),
            "error":self.error, "older":self.before.is_some(), "ready":self.history_loaded,
        });
        deliver(Event::Snapshot {
            session: Box::new(self.row()),
            transcript: self.timeline.clone(),
            asks: self.asks.values().map(|(_, ask)| ask.clone()).collect(),
            sequence: self.active.as_ref().map(|_| self.sequence),
        });
    }

    fn record(&mut self, dir: &Path, record: Value, deliver: &dyn Fn(Event)) -> io::Result<()> {
        match record["type"].as_str() {
            Some("host_ready") => {
                if record["protocol"] != 1 || record["sessionId"] != self.id.to_string() {
                    return Err(io::Error::other(
                        "Unexpected bundled Oxa protocol or session.",
                    ));
                }
                if !self.persisted {
                    self.persist(dir)?;
                    self.persisted = true;
                }
            }
            Some("response") => self.response(record, deliver)?,
            Some("message_start") if record["message"]["role"] == "assistant" => {
                self.reply = None;
            }
            Some("message_update") => {
                let delta = &record["assistantMessageEvent"];
                if delta["type"] == "text_delta"
                    && let Some(text) = delta["delta"].as_str()
                {
                    self.reply_delta(text, deliver);
                }
            }
            Some("message_end") if record["message"]["role"] == "assistant" => {
                if let Some(error) = record["message"]["errorMessage"].as_str() {
                    self.error = Some(error.into());
                }
            }
            Some("tool_execution_start" | "tool_execution_update" | "tool_execution_end") => {
                self.tool(&record);
                self.publish(deliver);
            }
            Some("extension_ui_request") => self.ask(&record, deliver)?,
            Some("notice") if record["level"] == "error" => {
                self.error = record["text"].as_str().map(str::to_owned);
            }
            Some("agent_settled") if self.active.is_some() => {
                let outcome = match record["result"]["outcome"].as_str() {
                    Some("interrupted") => SessionOutcome::Stopped,
                    Some("done") => SessionOutcome::Completed,
                    _ if record["aborted"] == true => SessionOutcome::Stopped,
                    _ => SessionOutcome::Failed,
                };
                self.settle(outcome);
                self.persist(dir)?;
                self.publish(deliver);
            }
            _ => {}
        }
        Ok(())
    }

    fn response(&mut self, record: Value, deliver: &dyn Fn(Event)) -> io::Result<()> {
        let key = record["id"].as_str();
        let success = record["success"] == true;
        let failure = || {
            record["error"]
                .as_str()
                .or_else(|| record["error"]["message"].as_str())
                .unwrap_or("The Oxa worker refused the request.")
                .to_owned()
        };
        if self
            .prompt
            .as_ref()
            .is_some_and(|request| Some(request.key.as_str()) == key)
        {
            let prompt = self.prompt.take().unwrap();
            if success && record["data"]["disposition"] == "started" {
                self.history_loaded = true;
                self.sequence += 1;
                let turn = Uuid::new_v4().to_string();
                self.active = Some(turn.clone());
                self.reply = None;
                self.error = None;
                self.saved.updated_at = super::now_unix();
                self.timeline
                    .items
                    .push(user_item(&turn, &turn, &prompt.text, prompt.source));
                self.publish(deliver);
                complete(
                    deliver,
                    prompt.key,
                    Ok(prompt.new.then(|| self.id.to_string())),
                );
            } else if success
                && record["data"]["disposition"] == "queued"
                && let Some(turn) = &self.active
            {
                self.timeline.items.push(user_item(
                    turn,
                    &Uuid::new_v4().to_string(),
                    &prompt.text,
                    prompt.source,
                ));
                self.publish(deliver);
                complete(deliver, prompt.key, Ok(None));
            } else {
                complete(deliver, prompt.key, Err(failure()));
            }
        } else if self
            .history_request
            .as_ref()
            .is_some_and(|(request, _)| Some(request.as_str()) == key)
        {
            let (key, older) = self.history_request.take().unwrap();
            if success {
                let items = history_items(&record["data"]["messages"]);
                if older {
                    self.timeline.items.splice(..0, items);
                } else {
                    self.timeline.items = items;
                    self.history_loaded = true;
                }
                self.before = record["data"]["nextBefore"].as_str().map(str::to_owned);
                self.publish(deliver);
            }
            complete(
                deliver,
                key,
                if success { Ok(None) } else { Err(failure()) },
            );
        } else if self.stop.as_deref().is_some_and(|stop| Some(stop) == key) {
            complete(
                deliver,
                self.stop.take().unwrap(),
                if success { Ok(None) } else { Err(failure()) },
            );
        }
        Ok(())
    }

    fn reply_delta(&mut self, text: &str, deliver: &dyn Fn(Event)) {
        let Some(turn) = self.active.clone() else {
            return;
        };
        let id = match self.reply.clone() {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                self.timeline
                    .items
                    .push(item(&turn, &id, "assistant", String::new(), Value::Null));
                self.reply = Some(id.clone());
                self.publish(deliver);
                id
            }
        };
        if let Some(item) = self
            .timeline
            .items
            .iter_mut()
            .rev()
            .find(|item| item.id == id)
        {
            item.text.push_str(text);
            deliver(Event::StreamText {
                thread: self.id.to_string(),
                part: id,
                delta: text.into(),
            });
        }
    }

    fn tool(&mut self, record: &Value) {
        let (Some(turn), Some(call), Some(name)) = (
            self.active.as_deref(),
            record["toolCallId"].as_str(),
            record["toolName"].as_str(),
        ) else {
            return;
        };
        let id = format!("{turn}/{call}");
        let status = match record["type"].as_str() {
            Some("tool_execution_end") if record["isError"] == true => "failed",
            Some("tool_execution_end") => "completed",
            _ => "running",
        };
        let result = record.get("result").unwrap_or(&record["partialResult"]);
        let output = content_text(&result["content"]);
        let existing = self
            .timeline
            .items
            .iter_mut()
            .rev()
            .find(|item| item.id == id);
        let args = record
            .get("args")
            .cloned()
            .or_else(|| existing.as_ref().map(|item| item.detail["args"].clone()))
            .unwrap_or_default();
        let next = tool_item(turn, &id, name, status, args, output);
        if let Some(existing) = existing {
            *existing = next;
        } else {
            self.timeline.items.push(next);
        }
    }

    fn cancel_dialog(&mut self, native: &str) -> io::Result<()> {
        self.send(json!({"type":"extension_ui_response", "id":native, "cancelled":true}))
    }

    fn ask(&mut self, record: &Value, deliver: &dyn Fn(Event)) -> io::Result<()> {
        let Some(native) = record["id"].as_str() else {
            return Ok(());
        };
        if !matches!(
            record["method"].as_str(),
            Some("confirm" | "input" | "select" | "editor")
        ) {
            return Ok(());
        }
        if record["method"] != "confirm" || self.stop.is_some() {
            return self.cancel_dialog(native);
        }
        let id = RequestId::Text(format!("{}/{native}", self.id));
        let ask = AskView {
            id: id.clone(),
            token: Uuid::new_v4().to_string(),
            thread: Some(self.id.to_string()),
            turn: self.active.clone(),
            item: None,
            command: None,
            choice_details: Vec::new(),
            title: record["title"].as_str().unwrap_or("Oxa approval").into(),
            detail: record["message"].as_str().unwrap_or_default().into(),
            choices: vec!["Allow once".into(), "Deny".into()],
            questions: Vec::new(),
            held_for_parent: false,
            lock_screen: None,
            // An Oxa approval names no item, so it carries no file changes.
            changes: Vec::new(),
            secret: None,
        };
        self.asks.insert(id, (native.into(), ask));
        self.publish(deliver);
        Ok(())
    }

    fn settle(&mut self, outcome: SessionOutcome) {
        if let Some(turn) = self.active.take() {
            self.saved.updated_at = super::now_unix();
            self.saved.result = Some(SessionResult {
                turn,
                completed_at: self.saved.updated_at,
                outcome,
            });
        }
        self.asks.clear();
    }

    fn finish_pending(&mut self, error: &str, deliver: &dyn Fn(Event)) {
        for key in [
            self.prompt.take().map(|prompt| prompt.key),
            self.history_request.take().map(|(key, _)| key),
            self.stop.take(),
        ]
        .into_iter()
        .flatten()
        {
            complete(deliver, key, Err(error.into()));
        }
    }

    fn disconnect(&mut self, dir: &Path, error: String, deliver: &dyn Fn(Event)) {
        if let Some(process) = self.process.take() {
            let _ = process.close();
        }
        if self.active.is_some() {
            self.settle(SessionOutcome::Failed);
            let _ = self.persist(dir);
        }
        self.finish_pending(&error, deliver);
        self.error = Some(error);
        if self.persisted {
            self.publish(deliver);
        }
    }
}

fn item(turn: &str, id: &str, role: &str, text: String, detail: Value) -> TimelineItem {
    TimelineItem {
        turn: turn.into(),
        id: id.into(),
        role: role.into(),
        text,
        detail,
        revision: 0,
    }
}

fn user_item(
    turn: &str,
    id: &str,
    text: &str,
    source: Option<ox_desk_core::session_message::Source>,
) -> TimelineItem {
    let detail = Item::UserMessage {
        source,
        content: vec![Content {
            text: Some(text.into()),
            path: None,
        }],
    };
    item(turn, id, "user", text.into(), json!(detail))
}

fn content_text(value: &Value) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_item(
    turn: &str,
    id: &str,
    name: &str,
    status: &str,
    args: Value,
    output: String,
) -> TimelineItem {
    let detail = if name == "bash" {
        Item::CommandExecution {
            cwd: None,
            command: args["command"].as_str().unwrap_or_default().into(),
            status: status.into(),
            aggregated_output: Some(output.clone()),
            exit_code: None,
        }
    } else {
        Item::ToolCall {
            status: status.into(),
            tool: name.into(),
        }
    };
    item(
        turn,
        id,
        "tool",
        format!("{name}\n{output}"),
        json!({"item":detail,"args":args,"status":status,"output":output}),
    )
}

fn history_items(messages: &Value) -> Vec<TimelineItem> {
    let mut items = Vec::new();
    let mut calls = HashMap::new();
    let mut turn = "oxa-history";
    for message in messages.as_array().into_iter().flatten() {
        let Some(id) = message["entryId"].as_str() else {
            continue;
        };
        let content = &message["content"];
        match message["role"].as_str() {
            Some("user") => {
                turn = id;
                let text = content.as_str().unwrap_or_default();
                // The literal prompt carries OX's context before Oxa's own runtime note.
                let (text, source) = text
                    .rsplit_once("\n\n<ox-context>\n")
                    .and_then(|(text, tail)| {
                        tail.split_once("\n</ox-context>")
                            .map(|(context, after)| (text, context, after))
                    })
                    .filter(|(_, _, after)| {
                        after.is_empty()
                            || after.starts_with("\n\n<env>\n")
                            || after.starts_with("\n\n[local time ")
                    })
                    .map_or((text, None), |(text, context, _)| {
                        (
                            text,
                            ox_desk_core::session_message::Source::context(context),
                        )
                    });
                items.push(user_item(turn, id, text, source));
            }
            Some("assistant") => {
                let text = content_text(content);
                if !text.is_empty() {
                    items.push(item(turn, id, "assistant", text, Value::Null));
                }
                for block in content.as_array().into_iter().flatten() {
                    if block["type"] == "toolCall"
                        && let Some(call) = block["id"].as_str()
                    {
                        calls.insert(call, &block["arguments"]);
                    }
                }
            }
            Some("toolResult") => {
                let name = message["toolName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .unwrap_or("Tool");
                let args = message["toolCallId"]
                    .as_str()
                    .and_then(|call| calls.get(call).copied())
                    .cloned()
                    .unwrap_or_default();
                let status = if message["isError"] == true {
                    "failed"
                } else {
                    "completed"
                };
                items.push(tool_item(
                    turn,
                    id,
                    name,
                    status,
                    args,
                    content_text(content),
                ));
            }
            _ => {}
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn reap_process_group_terminates_sigterm_ignoring_descendant_after_supervisor_exits() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("descendant.pid");
        // Supervisor exits immediately on SIGTERM (default), while its child traps SIGTERM.
        let child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!(
                    "/bin/sh -c \"trap '' TERM; sleep 60\" </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; sleep 60",
                    pid_file.display()
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        // Wait until the descendant PID has been written before tearing down.
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        let descendant_pid: i32 = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(parsed) = text.trim().parse::<i32>()
            {
                break parsed;
            }
            assert!(Instant::now() < wait_deadline, "descendant did not start");
            thread::sleep(Duration::from_millis(10));
        };
        let started = Instant::now();
        reap_process_group(child);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "reap took too long: {:?}",
            started.elapsed()
        );
        // Supervisor must be reaped (ESRCH).
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        // Descendant ignoring SIGTERM must also have been killed by SIGKILL.
        let kill_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if unsafe { libc::kill(descendant_pid, 0) } == -1 {
                break;
            }
            assert!(
                Instant::now() < kill_deadline,
                "SIGTERM-ignoring descendant {descendant_pid} survived group teardown"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}
