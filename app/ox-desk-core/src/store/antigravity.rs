//! Antigravity sessions on the official, user-installed ACP subprocess.
mod history;
mod wire;

use super::{Connection, Profile, Store, ThreadRow, catalog::now_secs};
use crate::session_message::Source;
use crate::{
    asks::{Ask, Decision},
    changed::Changed,
    codex::activity::{Activity, Change},
    links::{Link, LinkEvent, antigravity as pipe},
    mentions::ImageInput,
    runtime::{Access, RequestId},
    slash::Capabilities,
    transcript::{
        DeltaTarget, Transcript,
        item::{Content, Item},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use wire::{SessionOptions, ToolUpdate};

pub const PROVIDER: &str = "antigravity";
const PREFIX: &str = "antigravity:";
/// The draft row that starts a session on Antigravity's own default model.
const DEFAULT_MODEL: &str = "default";
use super::routes_thread::ModelInfo;
const TURN_CONTEXT_URI: &str = "ox://turn-context";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(90);
const IMAGE_UNSUPPORTED: &str =
    "This Antigravity CLI does not accept images. Update agy or remove the attachment.";

pub struct Project {
    path: OsString,
    ox: PathBuf,
    index: PathBuf,
    /// The operator's stock-client options file, or `None` for none.
    stock_clients: Option<PathBuf>,
    /// User-configured `[acp.<name>]` profile when serving a generic ACP route.
    acp_profile: Option<(String, crate::links::acp::AcpProfile)>,
    deliver: Arc<dyn Fn(LinkEvent) + Send + Sync>,
    sessions: HashMap<i64, Session>,
    history_loads: HashMap<String, u64>,
    permissions: HashMap<RequestId, (i64, RequestId)>,
    image_capability: Option<bool>,
    image_results: HashMap<String, (u64, Vec<ImageResult>)>,
    answered_models: HashMap<String, Vec<String>>,
}

#[derive(Debug)]
pub struct Event(EventKind);

#[derive(Debug)]
enum EventKind {
    Pipe {
        generation: i64,
        event: pipe::Event,
    },
    Tail {
        generation: i64,
        owner: String,
        result: Result<Option<history::Page>, String>,
    },
    Older {
        owner: String,
        load: u64,
        result: Result<history::Page, String>,
    },
}

impl Event {
    pub fn thread_hint(&self) -> Option<String> {
        match &self.0 {
            EventKind::Tail { owner, .. } | EventKind::Older { owner, .. } => Some(owner.clone()),
            EventKind::Pipe {
                event: pipe::Event::Update(params) | pipe::Event::Permission { params, .. },
                ..
            } => params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(|id| format!("{PREFIX}{id}")),
            EventKind::Pipe { .. } => None,
        }
    }

    pub(crate) fn unblocks(&self) -> bool {
        !matches!(
            self.0,
            EventKind::Pipe {
                event: pipe::Event::Update(_),
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalHistory {
    Unavailable,
    Pending,
    Loaded,
    NeedsLoad,
}

struct Session {
    link: pipe::Link,
    worker_gateway: Option<WorkerGateway>,
    owner: Option<String>,
    fork_from: Option<(String, String)>,
    first_prompt: Option<PromptInput>,
    start_mode: Option<Access>,
    start_model: Option<String>,
    start_effort: Option<String>,
    embedded_context: bool,
    system_prompt_append: bool,
    system_prompt_sent: bool,
    session_fork: bool,
    session_resume: bool,
    load_session: bool,
    local_history: LocalHistory,
    acp_opened: bool,
    image_input: bool,
    opening_image_request: Option<String>,
    prompts: BTreeMap<i64, SentPrompt>,
    turn_result: Option<PromptOutcome>,
    first_sender: Option<String>,
    session_instructions: Option<String>,
    first_attachment: Option<crate::memory::Attachment>,
    handoff: bool,
    worker: bool,
    routine: bool,
    pending: Option<(i64, Pending, Instant)>,
    options: SessionOptions,
    stream: Stream,
}

#[derive(Default)]
struct SpawnOptions {
    saved: Option<SavedSession>,
    fork_from: Option<(String, String)>,
    first_prompt: Option<PromptInput>,
    start_mode: Option<Access>,
    start_model: Option<String>,
    start_effort: Option<String>,
    handoff: bool,
    worker: bool,
}

struct WorkerGateway {
    config: Value,
    credential: crate::helper_identity::Credential,
}

impl WorkerGateway {
    fn hosted(ox: &Path, profile: &Profile) -> io::Result<Option<Self>> {
        let Some(socket) = std::env::var("OX_HOST_LIFETIME_SOCKET").ok() else {
            return Ok(None);
        };
        let credential =
            crate::helper_identity::Credential::awaiting_session(crate::host_protocol::Scope {
                project: profile.project.canonicalize()?,
                route: profile.route.clone(),
            })?;
        let (key, token) = credential.environment();
        let config = json!({
            "name":"ox_workers",
            "command": ox,
            "args":["--ox-antigravity-mcp-v1"],
            "env":[
                {"name":"OX_HOST_LIFETIME_SOCKET","value":socket},
                {"name":key,"value":token}
            ],
        });
        Ok(Some(Self { config, credential }))
    }
}

enum Pending {
    Initialize,
    Open,
    StartMode(Access, u64),
    StartModel(String),
    StartEffort(String),
    Mode(Access, u64),
    Model(String),
    Effort,
}

struct SentPrompt {
    input: PromptInput,
    attachment: Option<crate::memory::Attachment>,
    image_request: Option<String>,
    worker_notice: Option<u64>,
}

enum PromptOutcome {
    Rejected(String),
    Completed,
    Failed(String),
    Stopped,
}

impl PromptOutcome {
    fn from_reply(result: Result<Value, String>) -> Self {
        match result {
            Err(error) => Self::Rejected(error),
            Ok(value) => match value["stopReason"].as_str() {
                Some("cancelled") => Self::Stopped,
                Some("end_turn" | "max_tokens" | "max_turn_requests") => Self::Completed,
                Some("refusal") => Self::Failed("Antigravity refused the request.".into()),
                _ => Self::Failed("Antigravity returned an unknown stop reason.".into()),
            },
        }
    }

    // Successful injection receipts and rejected follow-ups can both arrive
    // after the runtime has reported how the turn ended.
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Stopped, _) | (_, Self::Stopped) => Self::Stopped,
            (failed @ Self::Failed(_), _) | (_, failed @ Self::Failed(_)) => failed,
            (Self::Completed, _) | (_, Self::Completed) => Self::Completed,
            (_, rejected) => rejected,
        }
    }
}

#[derive(Serialize)]
pub(super) struct ImageResult {
    request: String,
    accepted: bool,
}

#[derive(Clone)]
struct PromptInput {
    text: String,
    images: Vec<ImageInput>,
}

impl PromptInput {
    fn append_to(&self, prompt: &mut Vec<Value>) -> io::Result<()> {
        if !self.text.is_empty() {
            prompt.push(json!({"type":"text", "text": self.text}));
        }
        for image in &self.images {
            let (mime, data) = image.read_base64()?;
            prompt.push(json!({"type": "image", "mimeType": mime, "data": data}));
        }
        Ok(())
    }

    fn restore(self, store: &mut Store, owner: Option<&str>) {
        let draft = store.drafts.entry(owner.map(str::to_owned)).or_default();
        super::compose::Draft::with_input(self.text, self.images).restore_before(draft);
    }
}

#[derive(Default)]
struct Stream {
    turn: u64,
    turn_floor: u64,
    serial: u64,
    chunk: Option<(Chunk, String)>,
    user: String,
    user_images: usize,
    user_source: Option<Source>,
    next_source: Option<Source>,
    pending_user: Option<(String, String)>,
    tools: HashMap<String, ToolUpdate>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Chunk {
    User,
    Agent,
    Thought,
}

fn native_id(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIX).filter(|id| !id.is_empty())
}

impl Project {
    fn acp_profile_key(&self) -> Option<&str> {
        self.acp_profile.as_ref().map(|(name, _)| name.as_str())
    }
}

/// Validated session index filename for a user-configured `[acp.<name>]` profile.
/// Stock Antigravity continues to use `antigravity-sessions.json`.
pub fn acp_session_index_file_name(profile_name: &str) -> io::Result<String> {
    crate::links::acp::validate_profile_name(profile_name)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    Ok(format!("acp-sessions-{profile_name}.json"))
}

/// OX only indexes metadata for sessions it creates. History and account data
/// stay with Antigravity and are accessed via ACP.
pub fn saved_rows(index: &Path) -> io::Result<Vec<ThreadRow>> {
    Ok(saved_sessions(index)?
        .into_iter()
        .map(|saved| saved.row)
        .collect())
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    #[serde(flatten)]
    row: ThreadRow,
    /// Validated `[acp.<name>]` profile key when persisted by a generic ACP profile;
    /// `None` for the stock Antigravity CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_profile: Option<String>,
    /// Replay can omit a cancelled turn. Reserve its number so the next live
    /// result still has a new identity in the host and clients.
    #[serde(default)]
    turn_floor: u64,
}

impl SavedSession {
    fn profile_key(&self) -> Option<&str> {
        self.acp_profile
            .as_deref()
            .or_else(|| self.row.model_provider.strip_prefix("acp:"))
    }

    fn matches_profile(&self, acp_profile: Option<&str>, provider: &str) -> bool {
        self.profile_key() == acp_profile && self.row.model_provider == provider
    }
}

fn saved_sessions(index: &Path) -> io::Result<Vec<SavedSession>> {
    match File::open(index) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file)).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}

fn save_row(index: &Path, row: &ThreadRow, acp_profile: Option<&str>, turn: u64) -> io::Result<()> {
    let profile_owned = acp_profile.map(str::to_owned);
    crate::state_file::update_preference_at(index, Vec::<SavedSession>::new, |mut rows| {
        if let Some(saved) = rows.iter_mut().find(|r| {
            r.row.id == row.id
                && r.row.cwd == row.cwd
                && r.matches_profile(acp_profile, &row.model_provider)
        }) {
            saved.row = row.clone();
            saved.acp_profile = profile_owned;
            saved.turn_floor = saved.turn_floor.max(turn);
        } else {
            rows.push(SavedSession {
                row: row.clone(),
                acp_profile: profile_owned,
                turn_floor: turn,
            });
        }
        rows
    })
}

impl Session {
    fn request(&mut self, id: i64, kind: Pending, method: &str, params: Value) -> io::Result<()> {
        if !self.prompts.is_empty() {
            return Err(io::Error::other(
                "Wait for the Antigravity turn to finish before changing settings.",
            ));
        }
        self.link.request(id, method, params)?;
        self.pending = Some((id, kind, Instant::now() + CONTROL_TIMEOUT));
        Ok(())
    }
}

impl Store {
    pub fn open_antigravity(
        profile: Profile,
        path: OsString,
        ox: PathBuf,
        index: PathBuf,
        stock_clients: Option<PathBuf>,
        deliver: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let mut store = Self::with_link(
            profile,
            Link::Antigravity(Box::new(Project {
                path,
                ox,
                index,
                stock_clients,
                acp_profile: None,
                deliver: Arc::new(deliver),
                sessions: HashMap::new(),
                history_loads: HashMap::new(),
                permissions: HashMap::new(),
                image_capability: None,
                image_results: HashMap::new(),
                answered_models: HashMap::new(),
            })),
        );
        store.state = Connection::Ready;
        store.antigravity_list()?;
        Ok(store)
    }

    pub fn open_acp_profile(
        profile: Profile,
        acp_name: String,
        acp_profile: crate::links::acp::AcpProfile,
        path: OsString,
        ox: PathBuf,
        index: PathBuf,
        deliver: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        crate::links::acp::validate_profile_name(&acp_name)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let mut store = Self::with_link(
            profile,
            Link::Antigravity(Box::new(Project {
                path,
                ox,
                index,
                stock_clients: None,
                acp_profile: Some((acp_name, acp_profile)),
                deliver: Arc::new(deliver),
                sessions: HashMap::new(),
                history_loads: HashMap::new(),
                permissions: HashMap::new(),
                image_capability: None,
                image_results: HashMap::new(),
                answered_models: HashMap::new(),
            })),
        );
        store.state = Connection::Ready;
        store.antigravity_list()?;
        Ok(store)
    }

    fn agy(&self) -> &Project {
        let Link::Antigravity(project) = &self.link else {
            unreachable!("Antigravity store")
        };
        project
    }

    fn agy_mut(&mut self) -> &mut Project {
        let Link::Antigravity(project) = &mut self.link else {
            unreachable!("Antigravity store")
        };
        project
    }

    pub(super) fn is_antigravity(&self) -> bool {
        matches!(self.link, Link::Antigravity(_))
    }

    fn agy_generation(&self, id: &str) -> Option<i64> {
        self.agy()
            .sessions
            .iter()
            .find_map(|(generation, session)| {
                (session.owner.as_deref() == Some(id)).then_some(*generation)
            })
    }

    pub(super) fn antigravity_opening(&self) -> bool {
        self.is_antigravity()
            && self
                .agy()
                .sessions
                .values()
                .any(|s| s.first_prompt.is_some() || s.fork_from.is_some())
    }

    /// A cancelled or expired handoff or worker launch must not send its delayed first turn.
    pub fn drop_antigravity_handoff(&mut self) {
        if !self.is_antigravity() {
            return;
        }
        let generation = self
            .agy()
            .sessions
            .iter()
            .find_map(|(generation, session)| {
                ((session.handoff || session.worker) && session.first_prompt.is_some())
                    .then_some(*generation)
            });
        if let Some(generation) = generation {
            self.antigravity_remove(generation);
            self.changed.mark(Changed::THREADS);
        }
    }

    pub(super) fn antigravity_can_fork(&self, id: &str) -> bool {
        self.agy_generation(id).is_some_and(|generation| {
            let session = &self.agy().sessions[&generation];
            session.session_fork && session.pending.is_none() && session.prompts.is_empty()
        })
    }

    pub(super) fn antigravity_fork(&mut self, id: &str) -> io::Result<()> {
        if !self.antigravity_can_fork(id) {
            return Err(io::Error::other(
                "This Antigravity session cannot be forked right now.",
            ));
        }
        let native = native_id(id)
            .ok_or_else(|| io::Error::other("Unknown Antigravity session ID."))?
            .to_owned();
        let preview = self
            .catalog
            .get(id)
            .map(|row| row.title().to_owned())
            .unwrap_or_default();
        let start_mode = self
            .host_start_access(id)
            .or_else(|| self.antigravity_access(Some(id)));
        self.antigravity_spawn(SpawnOptions {
            fork_from: Some((native, preview)),
            start_mode,
            ..SpawnOptions::default()
        })
    }

    pub(super) fn antigravity_live(&self) -> Vec<String> {
        self.agy()
            .sessions
            .values()
            .filter_map(|s| s.owner.clone())
            .collect()
    }

    pub(super) fn antigravity_has_live(&self, id: &str) -> bool {
        self.agy_generation(id).is_some()
    }

    pub(super) fn antigravity_catalog(&self) -> io::Result<Vec<ThreadRow>> {
        let profile_key = self.agy().acp_profile_key();
        let mut rows: Vec<ThreadRow> = saved_sessions(&self.agy().index)?
            .into_iter()
            .filter(|saved| {
                saved.row.cwd == self.profile.project
                    && saved.matches_profile(profile_key, &self.profile.provider)
                    && native_id(&saved.row.id).is_some()
            })
            .map(|saved| saved.row)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at));
        Ok(rows)
    }

    pub(super) fn antigravity_list(&mut self) -> io::Result<()> {
        let query = self.query.to_lowercase();
        for row in self.antigravity_catalog()? {
            if self.catalog.get(&row.id).is_none()
                && (query.is_empty()
                    || row.title().to_lowercase().contains(&query)
                    || self.antigravity_has_live(&row.id))
            {
                self.catalog.insert(row);
            }
        }
        self.catalog_revision += 1;
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    pub(super) fn antigravity_reopen(&mut self) {
        for id in std::mem::take(&mut self.reopen) {
            if let Err(e) = self.antigravity_open(&id) {
                self.transcripts.entry(id.clone()).or_default().error = Some(e.to_string());
                self.changed.transcript(&id);
            }
        }
    }

    pub(super) fn antigravity_open(&mut self, id: &str) -> io::Result<()> {
        if self.antigravity_has_live(id) {
            return Ok(());
        }
        let saved = self.antigravity_saved(id)?;
        let fixed = self.host_start_access(id);
        let mode = if let Some(access) = self.routine_resume_access(id) {
            self.starting_access(fixed, Some(access))
        } else {
            self.requested_resume_access.get(id).copied().or(fixed)
        };
        self.antigravity_spawn(SpawnOptions {
            saved: Some(saved),
            start_mode: mode,
            ..SpawnOptions::default()
        })?;
        self.mark_loading(id);
        Ok(())
    }

    fn antigravity_saved(&self, id: &str) -> io::Result<SavedSession> {
        let profile_key = self.agy().acp_profile_key();
        saved_sessions(&self.agy().index)?
            .into_iter()
            .find(|saved| {
                let row = &saved.row;
                row.id == id
                    && row.cwd == self.profile.project
                    && saved.matches_profile(profile_key, &self.profile.provider)
                    && native_id(id).is_some()
            })
            .ok_or_else(|| {
                io::Error::other("This Antigravity session was not saved for this project.")
            })
    }

    pub(super) fn can_configure_saved_antigravity(&self, id: &str) -> bool {
        self.is_antigravity()
            && self.state == Connection::Ready
            && !self.antigravity_has_live(id)
            && !self.moving_threads.contains(id)
            && !self.in_terminal(id)
            && self.catalog.get(id).is_some()
    }

    fn antigravity_spawn(&mut self, opts: SpawnOptions) -> io::Result<()> {
        let SpawnOptions {
            saved,
            fork_from,
            first_prompt,
            start_mode,
            start_model,
            start_effort,
            handoff,
            worker,
        } = opts;
        self.seq += 1;
        let generation = self.seq;
        let deliver = Arc::clone(&self.agy().deliver);
        let worker_gateway = WorkerGateway::hosted(&self.agy().ox, &self.profile)?;
        let managed_keys =
            crate::ports::ox::managed_credential_env_keys(&self.agy().ox, &self.agy().path)
                .map_err(io::Error::other)?;
        let deliver_tail = Arc::clone(&deliver);
        let custom_acp = self.agy().acp_profile.clone();
        let link = if let Some((ref name, ref profile)) = custom_acp {
            pipe::Link::spawn_acp_profile(
                profile,
                name,
                &self.agy().path,
                &self.profile.project,
                &managed_keys,
                move |event| {
                    deliver(LinkEvent::Antigravity(Event(EventKind::Pipe {
                        generation,
                        event,
                    })))
                },
            )?
        } else {
            pipe::Link::spawn(
                &self.agy().path,
                &self.profile.project,
                start_mode == Some(Access::Yolo),
                &managed_keys,
                self.agy().stock_clients.as_deref(),
                move |event| {
                    deliver(LinkEvent::Antigravity(Event(EventKind::Pipe {
                        generation,
                        event,
                    })))
                },
            )?
        };
        let (session_instructions, session_attachment) =
            self.first_turn_session_instructions(worker_gateway.is_some());
        let (first_sender, first_attachment) = if first_prompt.is_some() {
            (self.sender_context(), session_attachment)
        } else {
            (None, None)
        };
        let (owner, turn_floor) =
            saved.map_or((None, 0), |saved| (Some(saved.row.id), saved.turn_floor));
        let local_history = if custom_acp.is_none()
            && let Some(owner_id) = owner.as_ref()
            && let Some(native) = native_id(owner_id)
            && history::has_transcript(native)
        {
            let owner_id = owner_id.clone();
            let native = native.to_owned();
            std::thread::Builder::new()
                .name("ox-agy-history".into())
                .spawn(move || {
                    let result = history::read_tail(&native).map_err(|err| err.to_string());
                    deliver_tail(LinkEvent::Antigravity(Event(EventKind::Tail {
                        generation,
                        owner: owner_id,
                        result,
                    })));
                })
                .ok()
                .map_or(LocalHistory::Unavailable, |_| LocalHistory::Pending)
        } else {
            LocalHistory::Unavailable
        };
        let mut session = Session {
            link,
            worker_gateway,
            owner,
            fork_from,
            first_prompt,
            start_mode,
            start_model,
            start_effort,
            handoff,
            worker,
            routine: self.routine_input(),
            embedded_context: false,
            system_prompt_append: false,
            system_prompt_sent: false,
            session_fork: false,
            session_resume: false,
            load_session: false,
            local_history,
            acp_opened: false,
            image_input: false,
            opening_image_request: None,
            prompts: BTreeMap::new(),
            turn_result: None,
            first_sender,
            session_instructions,
            first_attachment,
            pending: None,
            options: SessionOptions::default(),
            stream: Stream {
                turn_floor,
                ..Stream::default()
            },
        };
        session.request(
            generation,
            Pending::Initialize,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name":"ox", "title":"OX", "version":env!("CARGO_PKG_VERSION")}
            }),
        )?;
        self.agy_mut().sessions.insert(generation, session);
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    /// ACP can keep a session/prompt open until the whole turn ends. Each
    /// overlapping prompt has its own receipt, so one needn't hold the next.
    pub fn antigravity_notice_pending(&self, id: &str, notice: u64) -> bool {
        self.is_antigravity()
            && self.agy_generation(id).is_some_and(|generation| {
                self.agy().sessions[&generation]
                    .prompts
                    .values()
                    .any(|p| p.worker_notice == Some(notice))
            })
    }

    pub(super) fn antigravity_can_submit(&self, owner: Option<&str>) -> bool {
        match owner {
            None => !self.antigravity_opening(),
            Some(id) => {
                self.agy_generation(id)
                    .is_some_and(|generation| self.agy().sessions[&generation].pending.is_none())
                    && self
                        .transcript(id)
                        .is_some_and(|t| t.stop_requested.is_none())
            }
        }
    }

    pub(super) fn antigravity_handoff(&mut self, text: String) -> io::Result<()> {
        if !self.can_send(None) {
            return Err(io::Error::other("Wait for Antigravity to be ready."));
        }
        self.antigravity_spawn(SpawnOptions {
            first_prompt: Some(PromptInput {
                text,
                images: vec![],
            }),
            start_mode: self.next_access(),
            handoff: true,
            ..SpawnOptions::default()
        })?;
        self.next_preset = None;
        Ok(())
    }

    /// Start a host-owned Antigravity background worker without disturbing any operator draft.
    pub fn start_antigravity_worker_as(
        &mut self,
        text: String,
        access: Access,
        model: Option<String>,
        sender: crate::surface::Sender,
    ) -> io::Result<()> {
        let previous = self.sender.replace(sender);
        let result = self.start_antigravity_worker(text, access, model);
        self.sender = previous;
        result
    }

    pub fn start_antigravity_worker(
        &mut self,
        text: String,
        access: Access,
        model: Option<String>,
    ) -> io::Result<()> {
        if !self.is_antigravity() {
            return Err(io::Error::other("Not an Antigravity store."));
        }
        if !self.can_send(None) {
            return Err(io::Error::other("Wait for Antigravity to be ready."));
        }
        self.antigravity_spawn(SpawnOptions {
            first_prompt: Some(PromptInput {
                text,
                images: vec![],
            }),
            start_mode: Some(access),
            start_model: model,
            worker: true,
            ..SpawnOptions::default()
        })
    }

    pub fn antigravity_answering_models(&self, id: &str) -> &[String] {
        let Link::Antigravity(project) = &self.link else {
            return &[];
        };
        project.answered_models.get(id).map_or(&[], Vec::as_slice)
    }

    fn antigravity_record_answering_model(&mut self, id: &str) {
        let requested = self
            .agy_generation(id)
            .and_then(|g| self.agy().sessions[&g].start_model.clone());
        if let Some(model) = self.antigravity_confirmed_model(id, requested.as_deref()) {
            let models = self
                .agy_mut()
                .answered_models
                .entry(id.to_owned())
                .or_default();
            if !models.contains(&model) {
                models.push(model);
            }
        }
    }

    /// The confirmed model for a live Antigravity session. When a caller pinned a
    /// combined `agy models` ID (such as `gemini-4-neon-high`) and the session
    /// confirmed that base model plus effort, report that exact ID so `model_state`
    /// stays `confirmed`.
    pub fn antigravity_confirmed_model(&self, id: &str, requested: Option<&str>) -> Option<String> {
        if !self.is_antigravity() {
            return None;
        }
        let generation = self.agy_generation(id)?;
        let options = &self.agy().sessions[&generation].options;
        if let Some(requested) = requested
            && options.matches_model(requested)
        {
            return Some(requested.to_owned());
        }
        let model = options.capabilities().model;
        (!model.is_empty()).then_some(model)
    }

    pub(super) fn antigravity_submit(
        &mut self,
        owner: Option<&str>,
        command: Option<&str>,
    ) -> io::Result<()> {
        if !self.can_send(owner) {
            return Err(io::Error::other(
                "Wait for the Antigravity session to be ready.",
            ));
        }
        let input = match command {
            Some(text) => PromptInput {
                text: text.to_owned(),
                images: Vec::new(),
            },
            None => PromptInput {
                text: self.draft(owner).to_owned(),
                images: self.draft_images(owner).to_vec(),
            },
        };
        if input.text.trim().is_empty() && input.images.is_empty() {
            return Err(io::Error::other("Enter a message or attach an image."));
        }
        if let Some(id) = owner {
            let generation = self.agy_generation(id).expect("ready session");
            self.antigravity_prompt(generation, input, self.sender_context(), None)?;
            if command.is_none() {
                self.restored_drafts.remove(id);
            }
        } else {
            let next_options = self.draft_launch_options();
            self.next_options = None;
            let start_model = next_options
                .as_ref()
                .map(|options| options.model.clone())
                .filter(|model| !model.is_empty() && model != DEFAULT_MODEL);
            let start_effort = next_options
                .and_then(|options| options.effort)
                .filter(|effort| !effort.is_empty());
            self.antigravity_spawn(SpawnOptions {
                first_prompt: Some(input),
                start_mode: self.next_access(),
                start_model,
                start_effort,
                ..SpawnOptions::default()
            })?;
            self.next_preset = None;
        }
        if command.is_none() {
            self.drafts
                .insert(owner.map(str::to_owned), Default::default());
        }
        Ok(())
    }

    fn antigravity_prompt(
        &mut self,
        generation: i64,
        input: PromptInput,
        context: Option<String>,
        attachment: Option<crate::memory::Attachment>,
    ) -> io::Result<()> {
        self.seq += 1;
        let seq = self.seq;
        let worker_notice = self.worker_notice_id();
        let session = self
            .agy_mut()
            .sessions
            .get_mut(&generation)
            .expect("active session");
        let id = session.owner.clone().expect("prompt needs a session");
        let mut prompt = Vec::new();
        let mut attachment = attachment;
        let mut sent_attachment = if session.system_prompt_sent {
            attachment.take()
        } else {
            None
        };
        let source = context.as_deref().and_then(Source::context);
        if session.embedded_context
            && let Some(context) = context
        {
            prompt.push(json!({
                "type": "resource",
                "resource": {"uri":TURN_CONTEXT_URI, "mimeType":"text/plain", "text":context},
                "annotations": {"audience":["assistant"]}
            }));
            if sent_attachment.is_none() {
                sent_attachment = attachment.take();
            }
        }
        if !session.image_input && !input.images.is_empty() {
            return Err(io::Error::other(IMAGE_UNSUPPORTED));
        }
        input.append_to(&mut prompt)?;
        let item = user_item(input.text.clone(), input.images.len(), source);
        let params = json!({"sessionId": native_id(&id), "prompt":prompt});
        // An overlapping session/prompt steers the live ACP turn. Its reply and the
        // original reply may arrive in either order, with updates between them.
        let starting = session.prompts.is_empty();
        let number = if starting {
            session
                .stream
                .turn
                .max(session.stream.turn_floor)
                .checked_add(1)
                .ok_or_else(|| {
                    io::Error::other("Antigravity session turn numbers are exhausted.")
                })?
        } else {
            session.stream.turn
        };
        session.link.request(seq, "session/prompt", params)?;
        if starting {
            session.stream.turn = number;
            session.stream.tools.clear();
        }
        session.prompts.insert(
            seq,
            SentPrompt {
                input,
                attachment: sent_attachment,
                image_request: session.opening_image_request.take(),
                worker_notice,
            },
        );
        session.stream.chunk = None;
        let turn = number.to_string();
        let transcript = self.transcripts.entry(id.clone()).or_default();
        if starting {
            transcript.error = None;
            transcript.apply_activity(Activity {
                thread: id.clone(),
                turn: turn.clone(),
                change: Change::TurnStarted,
            });
        }
        let user_id = if starting {
            "user".into()
        } else {
            format!("steer:{seq}")
        };
        transcript.observe_item(turn, user_id, item, true, None);
        if let Some(row) = self.catalog.get_mut(&id) {
            row.updated_at = now_secs();
            let profile_key = self.agy().acp_profile_key().map(str::to_owned);
            if let Err(e) = save_row(
                &self.agy().index,
                self.catalog.get(&id).expect("updated row"),
                profile_key.as_deref(),
                number,
            ) {
                self.post_notice(format!("Could not save Antigravity session metadata: {e}"));
            }
        }
        self.changed.transcript(&id);
        self.changed.catalog_row(&id);
        Ok(())
    }

    pub(super) fn antigravity_stop(&mut self, id: &str) -> io::Result<()> {
        let generation = self
            .agy_generation(id)
            .ok_or_else(|| io::Error::other("No active Antigravity session"))?;
        let turn = self
            .transcript(id)
            .and_then(|t| t.active_turn())
            .ok_or_else(|| io::Error::other("This session has no active turn"))?
            .to_owned();
        self.agy().sessions[&generation]
            .link
            .notify("session/cancel", json!({"sessionId":native_id(id)}))?;
        // ACP requires pending permission requests to be cancelled with a cancelled prompt.
        self.antigravity_clear_asks(generation, true);
        self.transcripts
            .get_mut(id)
            .expect("active transcript")
            .stop_requested = Some(turn);
        Ok(())
    }

    pub(super) fn antigravity_load_older(&mut self, id: &str, cursor: &str) -> io::Result<()> {
        let Some((source, offset)) = history::parse_cursor(cursor) else {
            if let Some(t) = self.transcripts.get_mut(id) {
                t.cursor = None;
                self.changed.transcript(id);
            }
            return Ok(());
        };
        self.seq += 1;
        let load = self.seq as u64;
        self.agy_mut().history_loads.insert(id.into(), load);
        self.mark_loading(id);
        let deliver = Arc::clone(&self.agy().deliver);
        let owner = id.to_owned();
        let source = source.to_owned();
        std::thread::Builder::new()
            .name("ox-agy-history".into())
            .spawn(move || {
                let result = history::read_older(&source, offset).map_err(|err| err.to_string());
                deliver(LinkEvent::Antigravity(Event(EventKind::Older {
                    owner,
                    load,
                    result,
                })));
            })?;
        self.changed.transcript(id);
        Ok(())
    }

    pub(super) fn antigravity_end(&mut self, id: &str) -> io::Result<()> {
        let generation = self
            .agy_generation(id)
            .ok_or_else(|| io::Error::other("This Antigravity session has no live process"))?;
        if self
            .transcript(id)
            .is_some_and(|t| t.active_turn().is_some())
        {
            let _ = self.antigravity_stop(id);
        }
        if let Some(session) = self.antigravity_remove(generation) {
            self.antigravity_close_images(&session, id, true);
        }
        self.ended_threads.insert(id.into());
        self.changed.mark(Changed::THREADS);
        self.changed.transcript(id);
        Ok(())
    }

    pub(super) fn antigravity_pending_prompt(&self, id: &str) -> Option<i64> {
        let session = &self.agy().sessions[&self.agy_generation(id)?];
        session.prompts.keys().next_back().copied()
    }

    fn antigravity_remove(&mut self, generation: i64) -> Option<Session> {
        self.antigravity_clear_asks(generation, false);
        let session = self.agy_mut().sessions.remove(&generation)?;
        if let Some(id) = &session.owner
            && let Some(super::Promotion::Antigravity(seq)) = self.promotions.get(id)
            && session.prompts.contains_key(seq)
        {
            self.promotions.insert(
                id.clone(),
                super::Promotion::Finished(super::PromotionResult::Unknown),
            );
        }
        if let Some(id) = &session.owner
            && let Some(t) = self.transcripts.get_mut(id)
        {
            t.ready = false;
            t.verified = false;
            t.loading = false;
            t.interrupted |= t.active_turn.take().is_some();
        }
        Some(session)
    }

    /// Associate the accepted host action with its ACP result. ACP can reject
    /// an attachment after the host has acknowledged queueing the action.
    pub fn track_antigravity_image_request(&mut self, owner: Option<&str>, request: &str) {
        let session = self
            .agy_mut()
            .sessions
            .values_mut()
            .find(|session| match owner {
                Some(id) => session.owner.as_deref() == Some(id),
                None => session.first_prompt.is_some(),
            });
        if let Some(session) = session {
            if let Some(mut latest) = session.prompts.last_entry() {
                latest.get_mut().image_request = Some(request.to_owned());
            } else {
                session.opening_image_request = Some(request.to_owned());
            }
        }
    }

    fn antigravity_close_images(&mut self, session: &Session, id: &str, accepted: bool) {
        for request in session.opening_image_request.iter().chain(
            session
                .prompts
                .values()
                .filter_map(|p| p.image_request.as_ref()),
        ) {
            self.antigravity_record_image(id, session.stream.turn, request.clone(), accepted);
        }
    }

    fn antigravity_record_image(&mut self, id: &str, turn: u64, request: String, accepted: bool) {
        let (previous, results) = self.agy_mut().image_results.entry(id.into()).or_default();
        if *previous != turn {
            *previous = turn;
            results.clear();
        }
        results.push(ImageResult { request, accepted });
    }

    pub(super) fn antigravity_image_results(&self, id: &str) -> &[ImageResult] {
        self.agy()
            .image_results
            .get(id)
            .map_or(&[], |(_, results)| results.as_slice())
    }

    pub(super) fn antigravity_accepts_images(&self, id: Option<&str>) -> bool {
        // A new or recovered draft has no subprocess yet. Negotiate its actual
        // capabilities at initialize, before sending any attachment.
        id.and_then(|id| self.agy_generation(id))
            .map(|generation| self.agy().sessions[&generation].image_input)
            .or(self.agy().image_capability)
            .unwrap_or(true)
    }

    pub(super) fn antigravity_caps(&self, id: Option<&str>) -> Capabilities {
        id.and_then(|id| self.agy_generation(id))
            .map(|generation| self.agy().sessions[&generation].options.capabilities())
            .unwrap_or_else(|| {
                let mut caps = Capabilities {
                    provider: self.profile.provider.clone(),
                    ..Capabilities::default()
                };
                if id.is_none() {
                    caps.models = Arc::new(self.antigravity_draft_models());
                    caps.model = DEFAULT_MODEL.into();
                }
                caps
            })
    }

    /// Antigravity lists its models only inside a session. A new conversation offers
    /// a `default` row that starts it on Antigravity's own choice, as `agy` does,
    /// then the models the newest open session reported.
    fn antigravity_draft_models(&self) -> HashMap<String, ModelInfo> {
        let mut models: HashMap<String, ModelInfo> = self
            .agy()
            .sessions
            .iter()
            .map(|(generation, session)| (*generation, session.options.capabilities()))
            .filter(|(_, caps)| !caps.models.is_empty())
            .max_by_key(|(generation, _)| *generation)
            .map(|(_, caps)| (*caps.models).clone())
            .unwrap_or_default();
        for info in models.values_mut() {
            info.rank = info.rank.map(|rank| rank + 1);
        }
        models.insert(
            DEFAULT_MODEL.into(),
            ModelInfo {
                label: "Default".into(),
                rank: Some(0),
                is_default: true,
                ..ModelInfo::default()
            },
        );
        models
    }

    pub(super) fn antigravity_access(&self, id: Option<&str>) -> Option<Access> {
        let generation = self.agy_generation(id?)?;
        let session = &self.agy().sessions[&generation];
        if self.agy().acp_profile.is_none() && session.start_mode == Some(Access::Yolo) {
            return self
                .transcript(id?)
                .filter(|t| t.ready && t.verified)
                .map(|_| Access::Yolo);
        }
        session.options.access()
    }

    pub(super) fn antigravity_access_choices(&self, id: &str) -> Vec<Access> {
        let choices = Access::choices(crate::runtime::Runtime::Antigravity);
        let Some(generation) = self.agy_generation(id) else {
            return if self.can_configure_saved_antigravity(id) {
                choices.to_vec()
            } else {
                vec![]
            };
        };
        let session = &self.agy().sessions[&generation];
        if self.agy().acp_profile.is_some() {
            return session.options.available_access();
        }
        if session.start_mode == Some(Access::Yolo) {
            return if session.load_session || session.session_resume {
                choices.to_vec()
            } else {
                vec![]
            };
        }
        let mut offered = session.options.available_access();
        if (session.load_session || session.session_resume) && !offered.contains(&Access::Yolo) {
            offered.push(Access::Yolo);
        }
        offered
    }

    pub(super) fn antigravity_configuring(&self, id: &str) -> bool {
        self.agy_generation(id).is_some_and(|generation| {
            matches!(
                self.agy().sessions[&generation].pending,
                Some((
                    _,
                    Pending::Mode(_, _) | Pending::Model(_) | Pending::Effort,
                    _
                ))
            )
        })
    }

    pub(super) fn antigravity_set_access(&mut self, id: &str, access: Access) -> io::Result<()> {
        if self.can_configure_saved_antigravity(id) {
            self.antigravity_saved(id)?;
            self.restore_requested_resume_access(id, access);
            self.changed.transcript(id);
            return Ok(());
        }
        let generation = self
            .agy_generation(id)
            .ok_or_else(|| io::Error::other("Open an Antigravity session first."))?;
        if self.antigravity_access(Some(id)) == Some(access) {
            return Ok(());
        }
        let session = &self.agy().sessions[&generation];
        if self.agy().acp_profile.is_none()
            && (access == Access::Yolo || session.start_mode == Some(Access::Yolo))
        {
            if !session.load_session && !session.session_resume {
                return Err(io::Error::other(
                    "This Antigravity CLI cannot reopen the session in another mode.",
                ));
            }
            let saved = self.antigravity_saved(id)?;
            let start_model = self.transcript(id).and_then(|t| t.model.clone());
            let start_effort = session.options.effort();
            // The new subprocess only loads the journal after Initialize. Start
            // it first so a spawn failure leaves the current session usable.
            self.antigravity_spawn(SpawnOptions {
                saved: Some(saved),
                start_mode: Some(access),
                start_model,
                start_effort,
                ..SpawnOptions::default()
            })?;
            self.antigravity_remove(generation);
            self.restore_requested_resume_access(id, access);
            self.mark_loading(id);
            self.changed.transcript(id);
            return Ok(());
        }
        let custom_acp = self.agy().acp_profile.is_some();
        let baseline = session.options.mode_updates();
        let (method, params) = session
            .options
            .set_access(native_id(id).expect("session ID"), access)
            .ok_or_else(|| {
                io::Error::other(if custom_acp {
                    "This ACP agent did not advertise this mode."
                } else {
                    "Antigravity did not advertise this mode."
                })
            })?;
        self.antigravity_request(generation, Pending::Mode(access, baseline), method, params)
    }

    pub(super) fn antigravity_choose(
        &mut self,
        owner: Option<&str>,
        choice: super::routes_thread::Choice,
    ) -> io::Result<()> {
        let Some(id) = owner else {
            match choice {
                super::routes_thread::Choice::Model(model) => {
                    if !crate::claude_models::valid_model(&model) {
                        return Err(io::Error::other(
                            "Provide a valid Antigravity model ID such as gemini-4-neon or gemini-4-neon-high.",
                        ));
                    }
                    let effort = self.next_options.as_ref().and_then(|o| o.effort.clone());
                    self.next_options = Some(super::routes_thread::Options {
                        model,
                        effort,
                        ..super::routes_thread::Options::default()
                    });
                    return Ok(());
                }
                super::routes_thread::Choice::Effort(effort) => {
                    if effort.trim().is_empty()
                        || effort.len() > 64
                        || effort.chars().any(|c| c.is_whitespace() || c.is_control())
                    {
                        return Err(io::Error::other(
                            "Provide a valid Antigravity thinking level.",
                        ));
                    }
                    // Start from what the draft would launch, so a saved start model
                    // stays the model this thinking level applies to.
                    let mut next = self.draft_launch_options().unwrap_or_default();
                    next.effort = Some(effort);
                    self.next_options = Some(next);
                    return Ok(());
                }
                super::routes_thread::Choice::Speed(_) => {
                    return Err(io::Error::other(
                        "Antigravity does not advertise speed tiers.",
                    ));
                }
            }
        };
        let generation = self
            .agy_generation(id)
            .ok_or_else(|| io::Error::other("Open an Antigravity session first."))?;
        let native = native_id(id).expect("session ID");
        match choice {
            super::routes_thread::Choice::Model(model) => {
                let (method, params) = self.agy().sessions[&generation]
                    .options
                    .set_model(native, &model)
                    .ok_or_else(|| io::Error::other("Antigravity did not advertise this model."))?;
                self.antigravity_request(generation, Pending::Model(model), method, params)
            }
            super::routes_thread::Choice::Effort(effort) => {
                let (method, params) = self.agy().sessions[&generation]
                    .options
                    .set_effort(native, &effort)
                    .ok_or_else(|| {
                        io::Error::other("Antigravity did not advertise this thinking level.")
                    })?;
                self.antigravity_request(generation, Pending::Effort, method, params)
            }
            super::routes_thread::Choice::Speed(_) => Err(io::Error::other(
                "Antigravity does not advertise speed tiers.",
            )),
        }
    }

    fn antigravity_request(
        &mut self,
        generation: i64,
        pending: Pending,
        method: &str,
        params: Value,
    ) -> io::Result<()> {
        self.seq += 1;
        let seq = self.seq;
        self.agy_mut()
            .sessions
            .get_mut(&generation)
            .expect("active session")
            .request(seq, pending, method, params)?;
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    pub(crate) fn antigravity_deadline(&self) -> Option<Instant> {
        self.is_antigravity()
            .then(|| {
                self.agy()
                    .sessions
                    .values()
                    .filter_map(|s| s.pending.as_ref().map(|p| p.2))
                    .min()
            })
            .flatten()
    }

    pub(super) fn antigravity_tick(&mut self, now: Instant) {
        let expired: Vec<_> = self
            .agy()
            .sessions
            .iter()
            .filter_map(|(generation, s)| (s.pending.as_ref()?.2 <= now).then_some(*generation))
            .collect();
        for generation in expired {
            self.antigravity_failed(
                generation,
                "Antigravity did not answer its control request.".into(),
            );
        }
    }

    fn antigravity_failed(&mut self, generation: i64, why: String) {
        let Some(session) = self.antigravity_remove(generation) else {
            return;
        };
        let closed_owner = session
            .owner
            .as_ref()
            .filter(|_| session.first_prompt.is_none());
        if let Some(id) = closed_owner {
            self.ended_threads.insert(id.clone());
            let t = self.transcripts.entry(id.clone()).or_default();
            t.error = Some(why.clone());
            let resumed = self.resume_sends.remove(id);
            self.antigravity_close_images(&session, id, false);
            if resumed && session.opening_image_request.is_none() {
                let text = self.draft(Some(id)).to_owned();
                if !text.is_empty() {
                    self.restored_drafts.insert(
                        id.clone(),
                        vec![super::RestoredDraft {
                            message: format!("antigravity-resume-{generation}"),
                            text,
                        }],
                    );
                }
            }
            self.resume_senders.remove(id);
            self.changed.transcript(id);
        }
        if let Some(input) = session.first_prompt
            && !session.handoff
            && !session.worker
            && !session.routine
        {
            if self.next_preset.is_none() {
                self.next_preset = session.start_mode;
            }
            if self.next_options.is_none()
                && (session.start_model.is_some() || session.start_effort.is_some())
            {
                self.next_options = Some(super::routes_thread::Options {
                    model: session.start_model.unwrap_or_default(),
                    effort: session.start_effort,
                    ..super::routes_thread::Options::default()
                });
            }
            input.restore(self, None);
        }
        if why.starts_with("Antigravity ACP error -32000: Authentication required") {
            self.state = Connection::SignInRequired;
            self.changed.mark(Changed::CONNECTION);
            self.post_notice(
                "Sign in on this host with `agy acp --login`, then check the connection.",
            );
        } else if closed_owner.is_none() {
            self.post_notice(&why);
        }
        self.changed.mark(Changed::THREADS);
    }

    pub(super) fn antigravity_event(&mut self, event: Event) -> io::Result<()> {
        match event.0 {
            EventKind::Older {
                owner,
                load,
                result,
            } => {
                if self.agy().history_loads.get(&owner) != Some(&load) {
                    return Ok(());
                }
                self.agy_mut().history_loads.remove(&owner);
                let Some(t) = self.transcripts.get_mut(&owner) else {
                    return Ok(());
                };
                match result {
                    Ok(page) => {
                        t.prepend_history_page(page.items);
                        t.cursor = page.cursor;
                        t.loading = false;
                        t.error = None;
                    }
                    Err(err) => {
                        t.loading = false;
                        t.error = Some(err);
                    }
                }
                self.changed.transcript(&owner);
                Ok(())
            }
            EventKind::Tail {
                generation,
                owner,
                result,
            } => {
                let Some(session) = self.agy().sessions.get(&generation) else {
                    return Ok(());
                };
                if session.owner.as_deref() != Some(owner.as_str())
                    || session.local_history != LocalHistory::Pending
                {
                    return Ok(());
                }
                match result {
                    Ok(Some(page)) => {
                        self.agy_mut().history_loads.remove(&owner);
                        let acp_opened = self.agy().sessions[&generation].acp_opened;
                        let t = self.transcripts.entry(owner.clone()).or_default();
                        let previous = t.len();
                        *t = Transcript::default();
                        t.prepend_history_page(page.items);
                        t.host_history_replaced(previous);
                        t.cursor = page.cursor;
                        t.usage = page.usage;
                        t.loading = !acp_opened;
                        t.error = None;
                        self.agy_mut()
                            .sessions
                            .get_mut(&generation)
                            .expect("active session")
                            .local_history = LocalHistory::Loaded;
                        self.changed.transcript(&owner);
                        if acp_opened && let Err(e) = self.antigravity_after_open(generation) {
                            self.antigravity_failed(generation, e.to_string());
                        }
                    }
                    Ok(None) | Err(_) => {
                        let session = self
                            .agy_mut()
                            .sessions
                            .get_mut(&generation)
                            .expect("active session");
                        let acp_opened = session.acp_opened;
                        let open_in_flight = matches!(session.pending, Some((_, Pending::Open, _)));
                        session.local_history = if open_in_flight {
                            LocalHistory::NeedsLoad
                        } else {
                            LocalHistory::Unavailable
                        };
                        if acp_opened && let Err(e) = self.antigravity_fallback_load(generation) {
                            self.antigravity_failed(generation, e.to_string());
                        }
                    }
                }
                Ok(())
            }
            EventKind::Pipe { generation, event } => {
                if !self.agy().sessions.contains_key(&generation) {
                    return Ok(());
                }
                match event {
                    pipe::Event::Closed(reason) => self.antigravity_failed(generation, reason),
                    pipe::Event::Reply { id, result } => {
                        let session = self
                            .agy_mut()
                            .sessions
                            .get_mut(&generation)
                            .expect("active session");
                        if let Some(prompt) = session.prompts.remove(&id) {
                            self.antigravity_finish(generation, id, prompt, result);
                            return Ok(());
                        }
                        if session.pending.as_ref().is_none_or(|p| p.0 != id) {
                            return Ok(());
                        }
                        let (_, pending, _) = session.pending.take().expect("matched request");
                        if let Err(e) = self.antigravity_reply(generation, pending, result) {
                            self.antigravity_failed(generation, e.to_string());
                        }
                    }
                    pipe::Event::Update(params) => self.antigravity_update(generation, params),
                    pipe::Event::Permission { id, params } => {
                        self.antigravity_permission(generation, id, params)?
                    }
                }
                Ok(())
            }
        }
    }

    fn antigravity_reply(
        &mut self,
        generation: i64,
        pending: Pending,
        result: Result<Value, String>,
    ) -> io::Result<()> {
        let get_owner = |store: &Self| store.agy().sessions[&generation].owner.clone();
        let response = match (pending, result) {
            (Pending::Mode(_, _) | Pending::Model(_) | Pending::Effort, Err(error)) => {
                self.post_notice(&error);
                self.changed.mark(Changed::THREADS);
                return Ok(());
            }
            (pending, result) => (pending, result.map_err(io::Error::other)?),
        };
        let (pending, value) = response;
        match pending {
            Pending::Initialize => {
                if value["protocolVersion"].as_u64() != Some(1) {
                    return Err(io::Error::other(
                        "Antigravity did not negotiate ACP protocol version 1.",
                    ));
                }
                let agent_caps = &value["agentCapabilities"];
                let caps = &agent_caps["promptCapabilities"];
                let images = caps["image"] == true;
                let system_prompt_append =
                    agent_caps["_meta"]["antigravity"]["systemPrompt"]["append"] == true;
                let load_session = agent_caps["loadSession"] == true;
                let session_fork = agent_caps["sessionCapabilities"]["fork"].is_object()
                    || agent_caps["session_capabilities"]["fork"].is_object();
                let session_resume = agent_caps["sessionCapabilities"]["resume"].is_object()
                    || agent_caps["session_capabilities"]["resume"].is_object();
                let owner = get_owner(self);
                let resumed_images = owner.as_ref().is_some_and(|id| {
                    self.resume_sends.contains(id) && !self.draft_images(Some(id)).is_empty()
                });
                let project = self.agy_mut();
                project.image_capability = Some(images);
                let session = project
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.embedded_context = caps["embeddedContext"] == true;
                session.system_prompt_append = system_prompt_append;
                session.session_fork = session_fork;
                session.session_resume = session_resume;
                session.load_session = load_session;
                session.image_input = images;
                if !images
                    && (resumed_images
                        || session
                            .first_prompt
                            .as_ref()
                            .is_some_and(|input| !input.images.is_empty()))
                {
                    return Err(io::Error::other(IMAGE_UNSUPPORTED));
                }
                let fork_source = session.fork_from.as_ref().map(|(native, _)| native.clone());
                let servers: Vec<Value> = session
                    .worker_gateway
                    .iter()
                    .map(|gateway| gateway.config.clone())
                    .collect();
                let instructions = if system_prompt_append {
                    let text = session.session_instructions.clone();
                    if text.is_some() {
                        session.system_prompt_sent = true;
                    }
                    text
                } else {
                    None
                };
                let id = get_owner(self);
                let mut params = json!({"cwd": self.profile.project, "mcpServers":servers});
                if let Some(instructions) = instructions {
                    params["_meta"] =
                        json!({"antigravity": {"systemPrompt": {"append": instructions}}});
                }
                let method = if let Some(source) = fork_source {
                    if !session_fork {
                        return Err(io::Error::other(
                            "This Antigravity CLI cannot fork sessions. Update agy and retry.",
                        ));
                    }
                    params["sessionId"] = json!(source);
                    "session/fork"
                } else if let Some(id) = id.as_deref() {
                    let use_resume = session_resume
                        && matches!(
                            self.agy().sessions[&generation].local_history,
                            LocalHistory::Pending | LocalHistory::Loaded
                        );
                    params["sessionId"] = json!(native_id(id));
                    if use_resume {
                        "session/resume"
                    } else {
                        if !load_session {
                            return Err(io::Error::other(
                                "This Antigravity CLI cannot load saved sessions. Update agy and retry.",
                            ));
                        }
                        self.agy_mut()
                            .sessions
                            .get_mut(&generation)
                            .expect("active session")
                            .local_history = LocalHistory::Unavailable;
                        // session/load streams history before it replies. Reset the old view once
                        // the agent has confirmed it supports replay, so it cannot append duplicates.
                        if let Some(t) = self.transcripts.get_mut(id) {
                            let previous = t.len();
                            *t = Transcript::default();
                            t.loading = true;
                            t.host_history_replaced(previous);
                        }
                        "session/load"
                    }
                } else {
                    "session/new"
                };
                self.antigravity_request(generation, Pending::Open, method, params)?;
            }
            Pending::Open => {
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                if session.owner.is_none() {
                    let native = value["sessionId"]
                        .as_str()
                        .filter(|id| !id.trim().is_empty() && !id.chars().any(char::is_control))
                        .ok_or_else(|| {
                            io::Error::other("Antigravity returned no usable session ID.")
                        })?;
                    session.owner = Some(format!("{PREFIX}{native}"));
                }
                if let Some(gateway) = &session.worker_gateway {
                    gateway
                        .credential
                        .bind_session(session.owner.as_deref().expect("open session"));
                }
                session.acp_opened = true;
                let owner = session.owner.clone();
                let local_history = session.local_history;
                let pending_user = session.stream.take_pending_user();
                if let Some((turn, item, input)) = pending_user
                    && let Some(owner) = owner
                    && let Some(t) = self.transcripts.get_mut(&owner)
                {
                    t.observe_item(turn, item, input, true, None);
                }
                match local_history {
                    LocalHistory::Pending => return Ok(()),
                    LocalHistory::NeedsLoad => return self.antigravity_fallback_load(generation),
                    LocalHistory::Unavailable | LocalHistory::Loaded => {}
                }
                self.antigravity_after_open(generation)?;
            }
            Pending::Mode(access, baseline) | Pending::StartMode(access, baseline) => {
                let custom_acp = self.agy().acp_profile.is_some();
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                // Only infer confirmation from an empty legacy reply when no explicit
                // `current_mode_update` / `config_option_update` or reply mode field arrived
                // after the request was issued.
                if session.options.mode_updates() == baseline {
                    session.options.confirm_legacy_access(access);
                }
                if session.options.access() != Some(access) {
                    let msg = if custom_acp {
                        "This ACP agent did not confirm the requested mode."
                    } else {
                        "Antigravity did not confirm the requested mode."
                    };
                    if matches!(pending, Pending::Mode(_, _)) {
                        self.post_notice(msg);
                        if let Some(id) = get_owner(self) {
                            self.changed.transcript(&id);
                        }
                        self.changed.mark(Changed::THREADS);
                        return Ok(());
                    }
                    return Err(io::Error::other(msg));
                }
                if matches!(pending, Pending::StartMode(_, _)) {
                    self.antigravity_apply_start_options_or_ready(generation)?;
                } else if let Some(id) = get_owner(self) {
                    self.changed.transcript(&id);
                }
            }
            Pending::StartModel(model) => {
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                if value.get("configOptions").is_none() {
                    session.options.confirm_legacy_model(&model);
                }
                if !session.options.matches_model(&model) {
                    return Err(io::Error::other(format!(
                        "Antigravity did not confirm the requested model \"{model}\". Nothing was run."
                    )));
                }
                self.antigravity_apply_start_options_or_ready(generation)?;
            }
            Pending::StartEffort(effort) => {
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                if session.options.effort().as_deref() != Some(effort.as_str()) {
                    return Err(io::Error::other(
                        "Antigravity did not restore the session's reasoning effort.",
                    ));
                }
                self.antigravity_ready(generation)?;
            }
            Pending::Model(model) => {
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                if value.get("configOptions").is_none() {
                    session.options.confirm_legacy_model(&model);
                }
                let id = session.owner.clone().expect("model session");
                self.antigravity_publish_options(&id);
            }
            Pending::Effort => {
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.options.apply(&value);
                let id = session.owner.clone().expect("effort session");
                self.antigravity_publish_options(&id);
            }
        }
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    fn antigravity_after_open(&mut self, generation: i64) -> io::Result<()> {
        let custom_acp = self.agy().acp_profile.is_some();
        let session = self
            .agy_mut()
            .sessions
            .get_mut(&generation)
            .expect("active session");
        if let Some(mode) = session.start_mode
            && (custom_acp || mode != Access::Yolo)
            && session.options.access() != Some(mode)
        {
            let baseline = session.options.mode_updates();
            let native = session
                .owner
                .as_deref()
                .and_then(native_id)
                .expect("known session");
            let (method, params) = session.options.set_access(native, mode).ok_or_else(|| {
                io::Error::other(if custom_acp {
                    "This ACP agent does not offer the requested starting mode."
                } else {
                    "Antigravity does not offer the requested starting mode. Update agy and retry."
                })
            })?;
            return self.antigravity_request(
                generation,
                Pending::StartMode(mode, baseline),
                method,
                params,
            );
        }
        self.antigravity_apply_start_options_or_ready(generation)
    }

    fn antigravity_fallback_load(&mut self, generation: i64) -> io::Result<()> {
        let (owner, load_session, servers) = {
            let session = self
                .agy_mut()
                .sessions
                .get_mut(&generation)
                .expect("active session");
            session.local_history = LocalHistory::Unavailable;
            session.acp_opened = false;
            (
                session.owner.clone().expect("open session"),
                session.load_session,
                session
                    .worker_gateway
                    .iter()
                    .map(|gateway| gateway.config.clone())
                    .collect::<Vec<_>>(),
            )
        };
        if !load_session {
            return Err(io::Error::other(
                "This Antigravity CLI cannot load saved sessions. Update agy and retry.",
            ));
        }
        if let Some(t) = self.transcripts.get_mut(&owner) {
            let previous = t.len();
            *t = Transcript::default();
            t.loading = true;
            t.host_history_replaced(previous);
        }
        let params = json!({
            "cwd": self.profile.project,
            "mcpServers": servers,
            "sessionId": native_id(&owner),
        });
        self.antigravity_request(generation, Pending::Open, "session/load", params)
    }

    fn antigravity_apply_start_options_or_ready(&mut self, generation: i64) -> io::Result<()> {
        let session = &self.agy().sessions[&generation];
        let native = session
            .owner
            .as_deref()
            .and_then(native_id)
            .expect("known session");
        if let Some(model) = session.start_model.as_deref()
            && !session.options.matches_model(model)
        {
            let (method, params) = session.options.set_model(native, model).ok_or_else(|| {
                io::Error::other(format!(
                    "Antigravity did not advertise the requested model \"{model}\". Nothing was run."
                ))
            })?;
            return self.antigravity_request(
                generation,
                Pending::StartModel(model.to_owned()),
                method,
                params,
            );
        }
        if let Some(effort) = session.start_effort.as_deref()
            && session.options.effort().as_deref() != Some(effort)
        {
            let (method, params) = session.options.set_effort(native, effort).ok_or_else(|| {
                io::Error::other("Antigravity did not advertise the session's reasoning effort.")
            })?;
            return self.antigravity_request(
                generation,
                Pending::StartEffort(effort.to_owned()),
                method,
                params,
            );
        }
        self.antigravity_ready(generation)
    }

    fn antigravity_ready(&mut self, generation: i64) -> io::Result<()> {
        let session = self
            .agy_mut()
            .sessions
            .get_mut(&generation)
            .expect("active session");
        let id = session.owner.clone().expect("open session");
        let first = session.first_prompt.clone();
        let forked = session.fork_from.take();
        let first_sender = session.first_sender.take();
        let session_instructions = session.session_instructions.take();
        let system_prompt_sent = session.system_prompt_sent;
        let first_attachment = session.first_attachment.take();
        let first_context = if system_prompt_sent {
            first_sender
        } else {
            let mut parts = Vec::new();
            if let Some(sender) = first_sender {
                parts.push(sender);
            }
            if let Some(instructions) = session_instructions {
                parts.push(instructions);
            }
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        };
        session.stream.chunk = None;
        if let Some((source_native, preview)) = forked {
            let source_id = format!("{PREFIX}{source_native}");
            let source_turn = self
                .agy_generation(&source_id)
                .map(|g| self.agy().sessions[&g].stream.turn)
                .unwrap_or(0);
            if let Some(session) = self.agy_mut().sessions.get_mut(&generation) {
                session.stream.turn_floor = source_turn;
                session.stream.turn = source_turn;
            }
            if let Some(inherited) = self
                .transcripts
                .get(&source_id)
                .map(Transcript::clone_history)
            {
                self.transcripts.insert(id.clone(), inherited);
            } else {
                let t = self.transcripts.entry(id.clone()).or_default();
                t.loading = false;
                t.ready = true;
                t.verified = true;
                t.error = None;
            }
            self.ended_threads.remove(&id);
            let row: ThreadRow = serde_json::from_value(json!({
                "id":id, "cwd":self.profile.project, "modelProvider":self.profile.provider,
                "preview":preview.chars().take(120).collect::<String>(),
                "updatedAt":now_secs()
            }))
            .map_err(io::Error::other)?;
            if let Err(e) = save_row(
                &self.agy().index,
                &row,
                self.agy().acp_profile_key(),
                source_turn,
            ) {
                self.post_notice(format!("Could not save Antigravity session metadata: {e}"));
            }
            self.catalog.insert(row);
            self.catalog_revision += 1;
            self.host_opened = Some(id.clone());
            self.selected = Some(id.clone());
        } else {
            let t = self.transcripts.entry(id.clone()).or_default();
            t.loading = false;
            t.ready = true;
            t.verified = true;
            t.error = None;
            self.ended_threads.remove(&id);
            if let Some(input) = first {
                let request = crate::handoff::split_claude_turn(&input.text)
                    .map_or(input.text.as_str(), |(_, request)| request);
                let row: ThreadRow = serde_json::from_value(json!({
                    "id":id, "cwd":self.profile.project, "modelProvider":self.profile.provider,
                    "preview":request.lines().find(|s| !s.trim().is_empty()).unwrap_or("").chars().take(120).collect::<String>(),
                    "updatedAt":now_secs()
                })).map_err(io::Error::other)?;
                self.catalog.insert(row);
                self.catalog_revision += 1;
                if let Err(err) =
                    self.antigravity_prompt(generation, input, first_context, first_attachment)
                {
                    self.catalog.remove(&id);
                    return Err(err);
                }
                let session = self
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .expect("active session");
                session.first_prompt = None;
                let background = session.routine || session.worker;
                self.host_opened = Some(id.clone());
                if !background {
                    self.selected = Some(id.clone());
                }
            }
        }
        self.antigravity_publish_options(&id);
        self.changed.transcript(&id);
        if self.routine_resume_access(&id).is_none() {
            self.requested_resume_access.remove(&id);
        }
        if self.resume_sends.contains(&id) {
            self.flush_resume_sends();
        }
        Ok(())
    }

    fn antigravity_publish_options(&mut self, id: &str) {
        let caps = self.antigravity_caps(Some(id));
        let effort = self
            .agy_generation(id)
            .and_then(|generation| self.agy().sessions[&generation].options.effort());
        if let Some(t) = self.transcripts.get_mut(id) {
            t.model = (!caps.model.is_empty()).then_some(caps.model);
            t.effort = effort;
        }
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
    }

    fn antigravity_finish(
        &mut self,
        generation: i64,
        seq: i64,
        prompt: SentPrompt,
        result: Result<Value, String>,
    ) {
        let session = &self.agy().sessions[&generation];
        let id = session.owner.clone().expect("prompt session");
        let id = id.as_str();
        let number = session.stream.turn;
        let turn = number.to_string();
        if result.is_ok()
            && let Some(attachment) = prompt.attachment
        {
            self.remember_memory_attachment(id, attachment);
        }
        let promoted = matches!(self.promotions.get(id),Some(super::Promotion::Antigravity(request)) if *request == seq);
        if promoted {
            let outcome = match &result {
                Ok(_) => super::PromotionResult::Accepted,
                Err(error) => super::PromotionResult::Rejected(error.clone()),
            };
            self.promotions
                .insert(id.into(), super::Promotion::Finished(outcome));
        }
        let tracked = prompt.image_request.is_some();
        if let Some(request) = prompt.image_request {
            self.antigravity_record_image(id, number, request, result.is_ok());
        }
        if let Some(notice) = prompt.worker_notice {
            use super::WorkerNoticeReceipt;
            self.worker_notice_receipts.push(if result.is_ok() {
                WorkerNoticeReceipt::Accepted(notice)
            } else {
                WorkerNoticeReceipt::Rejected(notice)
            });
        }
        if let Err(error) = &result {
            if !promoted && prompt.worker_notice.is_none() {
                if !tracked {
                    self.restored_drafts
                        .entry(id.into())
                        .or_default()
                        .push(super::RestoredDraft {
                            message: format!("antigravity-{generation}-{seq}"),
                            text: prompt.input.text.clone(),
                        });
                }
                prompt.input.restore(self, Some(id));
            }
            if !self.agy().sessions[&generation].prompts.is_empty()
                || !self.transcripts.contains_key(id)
            {
                self.post_notice(error);
            }
        }
        self.changed.mark(Changed::THREADS);
        let session = self
            .agy_mut()
            .sessions
            .get_mut(&generation)
            .expect("prompt session");
        let outcome = PromptOutcome::from_reply(result);
        let outcome = match session.turn_result.take() {
            Some(prior) => prior.combine(outcome),
            None => outcome,
        };
        if !session.prompts.is_empty() {
            session.turn_result = Some(outcome);
            return;
        }
        self.antigravity_clear_asks(generation, true);
        if matches!(outcome, PromptOutcome::Completed) {
            self.antigravity_record_answering_model(id);
        }
        let (interrupted, error) = match outcome {
            PromptOutcome::Stopped => (true, None),
            PromptOutcome::Completed => (false, None),
            PromptOutcome::Failed(error) | PromptOutcome::Rejected(error) => (false, Some(error)),
        };
        if let Some(t) = self.transcripts.get_mut(id) {
            t.apply_activity(Activity {
                thread: id.into(),
                turn: turn.clone(),
                change: Change::TurnCompleted { error, interrupted },
            });
        }
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
    }

    fn antigravity_update(&mut self, generation: i64, params: Value) {
        let Some((native, update)) = wire::update(params) else {
            return;
        };
        let Link::Antigravity(project) = &mut self.link else {
            return;
        };
        let session = project
            .sessions
            .get_mut(&generation)
            .expect("active session");
        let Some(id) = session
            .owner
            .clone()
            .filter(|id| native_id(id) == Some(&native))
        else {
            return;
        };
        let opening = matches!(session.pending, Some((_, Pending::Open, _)));
        if let Some((_, Pending::Open, deadline)) = &mut session.pending {
            // Large session/load replays stay alive as long as chunks keep streaming.
            *deadline = Instant::now() + CONTROL_TIMEOUT;
        }
        let replay = opening || session.first_prompt.is_some();
        match update {
            wire::Update::Options(value) => {
                session.options.apply(&value);
                self.antigravity_publish_options(&id);
            }
            wire::Update::Commands(commands) => {
                session.options.apply_commands(commands);
                self.antigravity_publish_options(&id);
            }
            wire::Update::Metadata { title: name } => {
                if let Some(row) = self.catalog.get_mut(&id) {
                    row.name = name;
                    let row = row.clone();
                    let profile_key = self.agy().acp_profile_key().map(str::to_owned);
                    if let Err(e) = save_row(&self.agy().index, &row, profile_key.as_deref(), 0) {
                        self.post_notice(format!(
                            "Could not save Antigravity session metadata: {e}"
                        ));
                    }
                    self.catalog_revision += 1;
                    self.changed.catalog_row(&id);
                }
            }
            wire::Update::Usage { used, size } => {
                let total_tokens = i64::try_from(used).unwrap_or(i64::MAX);
                let tokens = || crate::usage::TokenCounts {
                    total_tokens,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    reasoning_output_tokens: 0,
                };
                if let Some(t) = self.transcripts.get_mut(&id) {
                    t.usage = Some(crate::usage::TokenUsage {
                        total: tokens(),
                        last: tokens(),
                        model_context_window: i64::try_from(size).ok(),
                    });
                    if size > 0 {
                        self.context_windows.push((t.model.clone(), size));
                    }
                    self.changed.transcript_content(&id);
                }
            }
            update => {
                let record_answer = !replay && matches!(update, wire::Update::AgentText { .. });
                let stream = &mut session.stream;
                let observed = if let Some(t) = self.transcripts.get_mut(&id)
                    && (replay || t.active_turn().is_some())
                {
                    stream.observe(t, update, replay, opening);
                    // Buffer session/load replay chunks until Pending::Open completes
                    // so host projection does not re-serialize O(M^2) frames mid-load.
                    if !opening {
                        self.changed.transcript_content(&id);
                    }
                    true
                } else {
                    false
                };
                if record_answer && observed {
                    self.antigravity_record_answering_model(&id);
                }
            }
        }
    }

    fn antigravity_permission(
        &mut self,
        generation: i64,
        id: RequestId,
        params: Value,
    ) -> io::Result<()> {
        let session = &self.agy().sessions[&generation];
        let valid = session.owner.as_deref().filter(|owner| {
            self.transcript(owner)
                .is_some_and(|t| t.active_turn().is_some() && t.stop_requested.is_none())
        });
        let Some((p, owner)) = wire::permission(params)
            .zip(valid)
            .filter(|(p, owner)| native_id(owner) == Some(&p.session) && !p.choices.is_empty())
        else {
            return session.link.reply(&id, cancelled());
        };
        let owner = owner.to_owned();
        let turn = session.stream.turn.to_string();
        self.seq += 1;
        let ask_id = RequestId::Text(format!("antigravity-{}", self.seq));
        let decisions: Vec<_> = p
            .choices
            .into_iter()
            .map(|option| {
                let mut decision = Decision::new(
                    option.label,
                    json!({
                        "outcome": {"outcome":"selected","optionId":option.id}
                    }),
                );
                decision.detail = option.detail;
                decision
            })
            .collect();
        let lock_screen = p
            .lock_screen
            .and_then(|pair| pair.validate(decisions.len(), 0));
        self.asks.push(Ask {
            reply_as_message: false,
            elicit_fields: Vec::new(),
            id: ask_id.clone(),
            thread: Some(owner),
            turn: Some(turn),
            item: Some(p.tool_id),
            title: p.title,
            detail: p.detail,
            command: p.command,
            questions: vec![],
            decisions,
            lock_screen,
            secret: None,
        });
        self.agy_mut().permissions.insert(ask_id, (generation, id));
        self.changed.mark(Changed::ASK | Changed::THREADS);
        Ok(())
    }

    pub(super) fn antigravity_answer(&mut self, id: &RequestId, answer: Value) -> io::Result<()> {
        let (generation, wire) = self
            .agy()
            .permissions
            .get(id)
            .ok_or_else(|| io::Error::other("Antigravity permission already resolved"))?;
        self.agy().sessions[generation].link.reply(wire, answer)?;
        self.agy_mut().permissions.remove(id);
        Ok(())
    }

    fn antigravity_clear_asks(&mut self, generation: i64, send_cancel: bool) {
        let ids: Vec<_> = self
            .agy()
            .permissions
            .iter()
            .filter_map(|(key, (owner, wire))| {
                (*owner == generation).then_some((key.clone(), wire.clone()))
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        let mut removed = std::collections::HashSet::with_capacity(ids.len());
        for (key, wire) in ids {
            if send_cancel && let Some(session) = self.agy().sessions.get(&generation) {
                let _ = session.link.reply(&wire, cancelled());
            }
            self.agy_mut().permissions.remove(&key);
            removed.insert(key);
        }
        self.asks.retain(|ask| !removed.contains(&ask.id));
        self.changed.mark(Changed::ASK | Changed::THREADS);
    }
}

fn user_item(text: String, images: usize, source: Option<Source>) -> Item {
    let mut content = Vec::with_capacity(images + 1);
    if !text.is_empty() {
        content.push(Content {
            text: Some(text),
            path: None,
        });
    }
    content.resize(
        content.len() + images,
        Content {
            text: None,
            path: None,
        },
    );
    Item::UserMessage { content, source }
}

fn cancelled() -> Value {
    json!({"outcome":{"outcome":"cancelled"}})
}

impl Stream {
    fn take_pending_user(&mut self) -> Option<(String, String, Item)> {
        let (turn, item) = self.pending_user.take()?;
        let text = std::mem::take(&mut self.user);
        let images = std::mem::take(&mut self.user_images);
        let source = self.user_source.take();
        Some((turn, item, user_item(text, images, source)))
    }

    fn flush_user(&mut self, t: &mut Transcript) {
        self.next_source = None;
        if let Some((turn, item, input)) = self.take_pending_user() {
            t.observe_item(turn, item, input, true, None);
        }
    }

    fn observe(
        &mut self,
        t: &mut Transcript,
        update: wire::Update,
        replay: bool,
        defer_user: bool,
    ) {
        use wire::Update;
        match update {
            Update::Sender(source) if replay => {
                self.flush_user(t);
                self.chunk = None;
                self.next_source = Some(source);
            }
            Update::UserContent { message_id, text } if replay => {
                if !matches!(&self.chunk, Some((Chunk::User, id)) if message_id.as_ref().is_none_or(|message| id.strip_prefix("User:") == Some(message.as_str())))
                {
                    let source = self.next_source.take();
                    self.flush_user(t);
                    self.turn += 1;
                    self.user.clear();
                    self.user_images = 0;
                    self.user_source = source;
                    self.tools.clear();
                }
                let (turn, item) = self.chunk(Chunk::User, message_id);
                if let Some(text) = text {
                    self.user.push_str(&text);
                } else {
                    self.user_images += 1;
                }
                if defer_user {
                    self.pending_user = Some((turn, item));
                } else {
                    self.pending_user = None;
                    t.observe_item(
                        turn,
                        item,
                        user_item(self.user.clone(), self.user_images, self.user_source),
                        true,
                        None,
                    );
                }
            }
            Update::AgentText { message_id, text } => {
                self.flush_user(t);
                let (turn, item) = self.chunk(Chunk::Agent, message_id);
                if replay {
                    t.observe_delta(turn, item, DeltaTarget::Agent, text);
                } else {
                    t.observe_live_delta(turn, item, DeltaTarget::Agent, text);
                }
            }
            Update::Thought { message_id, text } => {
                self.flush_user(t);
                let (turn, item) = self.chunk(Chunk::Thought, message_id);
                t.observe_delta(turn, item, DeltaTarget::Summary(0), text);
            }
            Update::Plan(text) => {
                self.flush_user(t);
                self.observe_plan(t, text);
            }
            Update::Tool(update) => {
                self.flush_user(t);
                self.chunk = None;
                let id = update.id().to_owned();
                let plan = update.plan();
                let tool = match self.tools.entry(id.clone()) {
                    std::collections::hash_map::Entry::Occupied(mut old) => {
                        old.get_mut().merge(update);
                        old.into_mut()
                    }
                    std::collections::hash_map::Entry::Vacant(new) => new.insert(update),
                };
                if tool.is_plan() {
                    if let Some(plan) = plan {
                        self.observe_plan(t, plan);
                    }
                } else {
                    t.observe_item(
                        self.turn.to_string(),
                        format!("tool:{id}"),
                        tool.item(),
                        true,
                        tool.output(),
                    );
                }
            }
            _ => {
                self.flush_user(t);
            }
        }
    }

    fn observe_plan(&mut self, t: &mut Transcript, text: String) {
        self.chunk = None;
        t.observe_item(
            self.turn.to_string(),
            "plan".into(),
            Item::Plan { text },
            true,
            None,
        );
    }

    fn chunk(&mut self, kind: Chunk, message_id: Option<String>) -> (String, String) {
        let message_id = message_id.map(|id| format!("{kind:?}:{id}"));
        if self.chunk.as_ref().is_none_or(|(current, id)| {
            *current != kind || message_id.as_ref().is_some_and(|message| message != id)
        }) {
            self.serial += 1;
            self.chunk = Some((
                kind,
                message_id.unwrap_or_else(|| format!("chunk:{}", self.serial)),
            ));
        }
        (
            self.turn.to_string(),
            self.chunk.as_ref().expect("new chunk").1.clone(),
        )
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn prompt_input_encodes_local_image_files_and_clipboard_images() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("diagram.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n\x01\x02\x03").unwrap();
        let input = PromptInput {
            text: "Inspect these".into(),
            images: vec![
                ImageInput::File(file),
                ImageInput::Clipboard(
                    "image/jpeg".into(),
                    Arc::from("data:image/jpeg;base64,/9j/"),
                ),
            ],
        };
        let mut prompt = Vec::new();
        input.append_to(&mut prompt).unwrap();
        assert_eq!(prompt.len(), 3);
        assert_eq!(prompt[0], json!({"type": "text", "text": "Inspect these"}));
        assert_eq!(prompt[1]["type"], "image");
        assert_eq!(prompt[1]["mimeType"], "image/png");
        assert_eq!(prompt[1]["data"], "iVBORw0KGgoBAgM=");
        assert_eq!(
            prompt[2],
            json!({"type": "image", "mimeType": "image/jpeg", "data": "/9j/"})
        );
    }

    #[test]
    fn promoted_antigravity_resume_waits_for_its_prompt_result() {
        use crate::settings_protocol::{VERSION, model::Snapshot};
        use crate::store::PromotionResult;
        for outcome in ["startup", "reject", "closed", "accepted"] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let id = "antigravity:saved";
            let row = serde_json::from_value(json!({"id":id,"cwd":dir,"modelProvider":PROVIDER}))
                .unwrap();
            save_row(&dir.join("agy-sessions.json"), &row, None, 0).unwrap();
            let mut store = open_agy(dir);
            let settings = serde_json::to_string(&Snapshot {
                version: VERSION,
                ..Default::default()
            })
            .unwrap();
            crate::executable::write(
                &dir.join("ox"),
                &format!("#!/bin/sh\n/bin/cat >/dev/null\necho '{settings}'\n"),
            );
            crate::executable::write(&dir.join("agy"), "#!/bin/sh\nexec /bin/cat >/dev/null\n");
            store.agy_mut().ox = dir.join("ox");
            store.agy_mut().path = dir.into();
            store.restore_ended(id, "saved", 1, None);
            store
                .send_client_message(Some(id.into()), "continue".into(), vec![])
                .unwrap();
            store.track_promotion(id);
            assert!(store.take_promotion_result(id).is_none());
            let generation = store.agy_generation(id).unwrap();
            if outcome == "startup" {
                store.antigravity_failed(generation, "startup failed".into());
            } else {
                store
                    .agy_mut()
                    .sessions
                    .get_mut(&generation)
                    .unwrap()
                    .pending = None;
                store.antigravity_ready(generation).unwrap();
                assert!(store.take_promotion_result(id).is_none());
                let seq = store.antigravity_pending_prompt(id).unwrap();
                if outcome == "closed" {
                    store.antigravity_failed(generation, "connection lost".into());
                } else {
                    let result = if outcome == "reject" {
                        Err("refused".into())
                    } else {
                        Ok(json!({"stopReason":"end_turn"}))
                    };
                    store
                        .antigravity_event(Event(EventKind::Pipe {
                            generation,
                            event: pipe::Event::Reply { id: seq, result },
                        }))
                        .unwrap();
                }
            }
            assert!(
                matches!(
                    (outcome, store.take_promotion_result(id)),
                    ("startup" | "reject", Some(PromotionResult::Rejected(_)))
                        | ("closed", Some(PromotionResult::Unknown))
                        | ("accepted", Some(PromotionResult::Accepted))
                ),
                "{outcome}"
            );
            assert!(store.draft(Some(id)).is_empty());
            assert!(!store.restored_drafts.contains_key(id));
        }
    }

    #[test]
    fn draft_effort_is_stored_preserved_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_antigravity(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Runtime::Antigravity.route(None),
                provider: PROVIDER.into(),
            },
            OsString::new(),
            PathBuf::new(),
            dir.path().join("agy-sessions.json"),
            None,
            |_| {},
        )
        .unwrap();
        assert!(store.options(None).effort.is_none());
        store
            .choose(
                None,
                super::super::routes_thread::Choice::Effort("high".into()),
            )
            .unwrap();
        assert_eq!(store.options(None).effort.as_deref(), Some("high"));

        // Choosing a draft model preserves the chosen draft effort.
        store
            .choose(
                None,
                super::super::routes_thread::Choice::Model("gemini-4-neon".into()),
            )
            .unwrap();
        assert_eq!(store.options(None).model, "gemini-4-neon");
        assert_eq!(store.options(None).effort.as_deref(), Some("high"));

        // Invalid or empty efforts and speed tiers are rejected.
        assert!(
            store
                .choose(
                    None,
                    super::super::routes_thread::Choice::Effort("  ".into())
                )
                .is_err()
        );
        assert!(
            store
                .choose(None, super::super::routes_thread::Choice::Speed(None))
                .is_err()
        );
    }

    fn open_agy(dir: &std::path::Path) -> Store {
        Store::open_antigravity(
            Profile {
                project: dir.to_path_buf(),
                route: crate::runtime::Runtime::Antigravity.route(None),
                provider: PROVIDER.into(),
            },
            OsString::new(),
            PathBuf::new(),
            dir.join("agy-sessions.json"),
            None,
            |_| {},
        )
        .unwrap()
    }

    /// Antigravity starts a new session on the draft's model, else on the saved start
    /// model, else on its own default; the draft names no model until one is chosen.
    #[test]
    fn a_new_antigravity_session_starts_on_the_chosen_or_saved_model() {
        use crate::runtime::Runtime;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(crate::start_models::FILE);
        let mut store = open_agy(dir.path());
        store.set_start_models_file(Some(file.clone()));
        assert_eq!(store.options(None).model, "default");
        assert_eq!(store.command_caps(None).model_display("default"), "Default");
        assert_eq!(store.draft_launch_options(), None);

        store.remember_start_model("gemini-4-neon").unwrap();
        assert_eq!(store.options(None).model, "gemini-4-neon");
        assert_eq!(
            store.draft_launch_options().map(|o| o.model).as_deref(),
            Some("gemini-4-neon")
        );
        // The draft's own choice wins over the saved model.
        store
            .choose(
                None,
                super::super::routes_thread::Choice::Model("gemini-4-neon-high".into()),
            )
            .unwrap();
        assert_eq!(store.options(None).model, "gemini-4-neon-high");
        store.next_options = None;
        store.remember_start_model("default").unwrap();
        assert_eq!(
            crate::start_models::read_at(&file, Runtime::Antigravity),
            None
        );
        assert_eq!(store.options(None).model, "default");
    }

    /// Before any session reports Antigravity's models, `/model <id>` is how a person
    /// picks one: from the palette, a client or the composer it is saved like the
    /// picker's choice, and `/model default` clears it.
    #[test]
    fn every_antigravity_draft_model_path_saves_the_start_model() {
        super::super::routes_thread::draft_model_paths::every_path_saves_and_clears_the_start_model(
            open_agy,
            crate::runtime::Runtime::Antigravity,
            "gemini-4-neon",
            "-flag",
        );
    }

    /// Choosing only a thinking level for a new conversation keeps the saved start
    /// model: the first send launches that model at that level, not Antigravity's own.
    #[test]
    fn an_antigravity_draft_effort_choice_keeps_the_saved_start_model() {
        use crate::runtime::Runtime;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(crate::start_models::FILE);
        crate::start_models::write_at(&file, Runtime::Antigravity, Some("gemini-4-neon")).unwrap();
        let mut store = open_agy(dir.path());
        store.set_start_models_file(Some(file));
        store
            .choose(
                None,
                super::super::routes_thread::Choice::Effort("high".into()),
            )
            .unwrap();
        let launch = store.draft_launch_options().expect("draft options");
        assert_eq!(launch.model, "gemini-4-neon");
        assert_eq!(launch.effort.as_deref(), Some("high"));
        assert_eq!(store.options(None).model, "gemini-4-neon");
    }

    /// A worker, handoff or routine launched without a model of its own starts on
    /// Antigravity's own default, never on the person's saved start model.
    #[test]
    fn an_automated_antigravity_launch_ignores_the_saved_start_model() {
        use crate::runtime::Runtime;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(crate::start_models::FILE);
        crate::start_models::write_at(&file, Runtime::Antigravity, Some("gemini-4-neon")).unwrap();
        let mut store = open_agy(dir.path());
        store.set_start_models_file(Some(file));
        assert!(store.draft_launch_options().is_some());
        let previous = store.set_automated_launch(true);
        assert_eq!(store.draft_launch_options(), None);
        store.set_automated_launch(previous);
        assert!(store.draft_launch_options().is_some());
    }

    /// OpenCode's model is its API route: a new conversation picks it by choosing the
    /// route before the first message, and the project's default route for new threads
    /// remembers it. It takes no saved start model.
    #[test]
    fn an_opencode_draft_runs_on_its_route_model_and_saves_no_start_model() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let mut oc = Store::open_opencode(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Runtime::OpenCode.route(Some("openrouter/fast".into())),
                provider: super::super::opencode::PROVIDER.into(),
            },
            tx,
        );
        let file = dir.path().join(crate::start_models::FILE);
        let saved = r#"{"opencode":"openrouter/other"}"#;
        std::fs::write(&file, saved).unwrap();
        oc.set_start_models_file(Some(file.clone()));
        assert_eq!(oc.options(None).model, "openrouter/fast");
        assert_eq!(oc.draft_launch_options(), None);
        oc.remember_start_model("openrouter/slow").unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            saved,
            "OpenCode saves nothing"
        );
        assert_eq!(oc.options(None).model, "openrouter/fast");
    }

    #[test]
    fn antigravity_and_opencode_parse_ox_owned_and_acp_slash_commands() {
        use crate::slash::{Action as SlashAction, NativeCommand};
        let dir = tempfile::tempdir().unwrap();
        let agy = Store::open_antigravity(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Runtime::Antigravity.route(None),
                provider: PROVIDER.into(),
            },
            OsString::new(),
            PathBuf::new(),
            dir.path().join("agy-sessions.json"),
            None,
            |_| {},
        )
        .unwrap();
        assert!(agy.has_command_schema());
        assert_eq!(agy.parse_command(None, "/new"), Some(SlashAction::New));
        assert_eq!(agy.parse_command(None, "/clear"), Some(SlashAction::New));
        assert_eq!(
            agy.parse_command(None, "/resume"),
            Some(SlashAction::Resume)
        );
        assert_eq!(
            agy.parse_command(None, "/status"),
            Some(SlashAction::Native(NativeCommand::Status))
        );
        assert_eq!(
            agy.parse_command(None, "/model gemini-4-neon"),
            Some(SlashAction::Native(NativeCommand::Model(
                "gemini-4-neon".into()
            )))
        );
        assert_eq!(
            agy.parse_command(None, "/terminal"),
            Some(SlashAction::Terminal)
        );
        assert_eq!(agy.parse_command(None, "/unadvertised"), None);
        assert_eq!(agy.command_caps(None).provider, PROVIDER);

        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let oc = Store::open_opencode(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Runtime::OpenCode.route(Some("openrouter/fast".into())),
                provider: super::super::opencode::PROVIDER.into(),
            },
            tx,
        );
        assert!(oc.has_command_schema());
        assert_eq!(oc.parse_command(None, "/new"), Some(SlashAction::New));
        assert_eq!(oc.parse_command(None, "/clear"), Some(SlashAction::New));
        assert_eq!(oc.parse_command(None, "/resume"), Some(SlashAction::Resume));
        assert_eq!(
            oc.parse_command(None, "/status"),
            Some(SlashAction::Native(NativeCommand::Status))
        );
        assert_eq!(oc.parse_command(None, "/terminal"), None);
        assert_eq!(oc.parse_command(None, "/model other"), None);
        assert_eq!(oc.parse_command(None, "/unknown"), None);
        assert_eq!(
            oc.command_caps(None).provider,
            super::super::opencode::PROVIDER
        );
        assert_eq!(oc.command_caps(None).model, "openrouter/fast");
    }

    #[test]
    fn replay_discards_an_unpaired_sender_before_an_agent_reply() {
        let mut stream = Stream::default();
        let mut transcript = Transcript::default();
        for update in [
            wire::Update::Sender(Source::Worker),
            wire::Update::AgentText {
                message_id: None,
                text: "reply".into(),
            },
            wire::Update::UserContent {
                message_id: None,
                text: Some("later".into()),
            },
        ] {
            stream.observe(&mut transcript, update, true, true);
        }
        stream.flush_user(&mut transcript);
        let key = transcript.last_key().unwrap();
        assert_eq!(
            transcript.entry(&key).unwrap().item,
            user_item("later".into(), 0, None)
        );
    }

    #[test]
    fn replay_binds_context_to_one_prompt_without_showing_memory() {
        for context in [
            json!({"type":"resource","resource":{"uri":TURN_CONTEXT_URI,"text":"OX generated this worker status update.\nsecret"}}),
            json!({"type":"text","text":"Content of ox://turn-context:\nOX generated this worker status update.\nsecret"}),
        ] {
            let mut stream = Stream::default();
            let mut transcript = Transcript::default();
            let (_,stamp)=wire::update(json!({"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":context}})).unwrap();
            stream.observe(&mut transcript, stamp, true, true);
            for (id, expected) in [("one", Some(Source::Worker)), ("two", None)] {
                stream.observe(
                    &mut transcript,
                    wire::Update::UserContent {
                        message_id: Some(id.into()),
                        text: Some("hello".into()),
                    },
                    true,
                    true,
                );
                stream.flush_user(&mut transcript);
                let key = transcript.last_key().unwrap();
                assert_eq!(
                    transcript.entry(&key).unwrap().item,
                    user_item("hello".into(), 0, expected)
                );
            }
            assert_eq!(transcript.len(), 2);
        }
    }

    #[test]
    fn deferred_user_replay_flushes_on_transition_and_explicit_flush() {
        let mut stream = Stream::default();
        let mut transcript = Transcript::default();
        stream.observe(
            &mut transcript,
            wire::Update::UserContent {
                message_id: Some("u1".into()),
                text: Some("hello ".into()),
            },
            true,
            true,
        );
        stream.observe(
            &mut transcript,
            wire::Update::UserContent {
                message_id: Some("u1".into()),
                text: Some("world".into()),
            },
            true,
            true,
        );
        // Buffered until the next update kind or Pending::Open completion.
        assert_eq!(transcript.len(), 0);
        stream.observe(
            &mut transcript,
            wire::Update::AgentText {
                message_id: Some("a1".into()),
                text: "reply".into(),
            },
            true,
            true,
        );
        assert_eq!(transcript.len(), 2);
        // Trailing user prompt flushes on explicit flush_user (Pending::Open end).
        stream.observe(
            &mut transcript,
            wire::Update::UserContent {
                message_id: Some("u2".into()),
                text: Some("tail".into()),
            },
            true,
            true,
        );
        assert_eq!(transcript.len(), 2);
        stream.flush_user(&mut transcript);
        assert_eq!(transcript.len(), 3);
    }

    #[test]
    fn distinct_acp_profiles_never_overwrite_same_session_id_even_in_shared_or_scoped_indexes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            acp_session_index_file_name("alpha").unwrap(),
            "acp-sessions-alpha.json"
        );
        assert_eq!(
            acp_session_index_file_name("beta").unwrap(),
            "acp-sessions-beta.json"
        );
        assert!(acp_session_index_file_name("../escape").is_err());

        // Even if two profiles target the exact same file path and identical `(id, cwd)`,
        // row persistence and lookup key on the profile identity so neither clobbers the other.
        let shared_index = dir.path().join("shared-acp-index.json");
        let id = "antigravity:sess-shared-1";
        let alpha_row: ThreadRow = serde_json::from_value(json!({
            "id": id,
            "cwd": dir.path(),
            "modelProvider": "acp:alpha",
            "preview": "Alpha conversation",
            "updatedAt": 100
        }))
        .unwrap();
        let beta_row: ThreadRow = serde_json::from_value(json!({
            "id": id,
            "cwd": dir.path(),
            "modelProvider": "acp:beta",
            "preview": "Beta conversation",
            "updatedAt": 200
        }))
        .unwrap();

        save_row(&shared_index, &alpha_row, Some("alpha"), 3).unwrap();
        save_row(&shared_index, &beta_row, Some("beta"), 7).unwrap();

        let dummy_profile = crate::links::acp::AcpProfile {
            command: "dummy-acp".into(),
            ..Default::default()
        };
        let alpha_store = Store::open_acp_profile(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Route::acp_profile("alpha"),
                provider: "acp:alpha".into(),
            },
            "alpha".into(),
            dummy_profile.clone(),
            OsString::new(),
            PathBuf::new(),
            shared_index.clone(),
            |_| {},
        )
        .unwrap();
        let beta_store = Store::open_acp_profile(
            Profile {
                project: dir.path().to_path_buf(),
                route: crate::runtime::Route::acp_profile("beta"),
                provider: "acp:beta".into(),
            },
            "beta".into(),
            dummy_profile,
            OsString::new(),
            PathBuf::new(),
            shared_index,
            |_| {},
        )
        .unwrap();

        let alpha_saved = alpha_store.antigravity_saved(id).unwrap();
        assert_eq!(alpha_saved.row.title(), "Alpha conversation");
        assert_eq!(alpha_saved.row.model_provider, "acp:alpha");
        assert_eq!(alpha_saved.acp_profile.as_deref(), Some("alpha"));
        assert_eq!(alpha_saved.turn_floor, 3);
        assert_eq!(alpha_store.antigravity_catalog().unwrap().len(), 1);

        let beta_saved = beta_store.antigravity_saved(id).unwrap();
        assert_eq!(beta_saved.row.title(), "Beta conversation");
        assert_eq!(beta_saved.row.model_provider, "acp:beta");
        assert_eq!(beta_saved.acp_profile.as_deref(), Some("beta"));
        assert_eq!(beta_saved.turn_floor, 7);
        assert_eq!(beta_store.antigravity_catalog().unwrap().len(), 1);
    }

    #[test]
    fn custom_acp_profile_negotiates_yolo_mode_and_never_falsely_reports_unoffered_or_unconfirmed_yolo()
     {
        use crate::actions::Action;
        use crate::settings_protocol::{VERSION, model::Snapshot};

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let settings = serde_json::to_string(&Snapshot {
            version: VERSION,
            ..Default::default()
        })
        .unwrap();
        crate::executable::write(
            &dir.join("ox"),
            &format!("#!/bin/sh\n/bin/cat >/dev/null\necho '{settings}'\n"),
        );
        crate::executable::write(
            &dir.join("custom-acp-stub"),
            "#!/bin/sh\nexec /bin/cat >/dev/null\n",
        );

        let open_custom_store = |index_name: &str| {
            let acp_profile = crate::links::acp::AcpProfile {
                command: "custom-acp-stub".into(),
                ..Default::default()
            };
            let mut store = Store::open_acp_profile(
                Profile {
                    project: dir.to_path_buf(),
                    route: crate::runtime::Route::acp_profile("custom"),
                    provider: "acp:custom".into(),
                },
                "custom".into(),
                acp_profile,
                dir.as_os_str().to_os_string(),
                dir.join("ox"),
                dir.join(index_name),
                |_| {},
            )
            .unwrap();
            store.use_preferences_in(dir.join("prefs"));
            store
        };

        // 1. Agent does NOT advertise a bypass/YOLO mode:
        //    starting with Access::Yolo fails cleanly, restores the draft, and never reports YOLO.
        {
            let mut store = open_custom_store("no-yolo-start.json");
            store.set_next_access(Access::Yolo);
            store
                .dispatch(Action::SendText(None, "run without bypass".into()))
                .unwrap();
            let generation = *store.agy().sessions.keys().next().unwrap();
            let init_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: init_id,
                        result: Ok(json!({
                            "protocolVersion": 1,
                            "agentCapabilities": {"loadSession": true}
                        })),
                    },
                }))
                .unwrap();
            let open_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: open_id,
                        result: Ok(json!({
                            "sessionId": "s-no-yolo",
                            "modes": {
                                "currentModeId": "default",
                                "availableModes": [{"id": "default"}, {"id": "plan"}]
                            }
                        })),
                    },
                }))
                .unwrap();

            assert!(store.agy().sessions.is_empty());
            assert_eq!(store.applied_access(Some("antigravity:s-no-yolo")), None);
            assert_eq!(store.draft(None), "run without bypass");
            assert!(
                store
                    .notice()
                    .is_some_and(|msg| msg.contains("does not offer the requested starting mode")),
                "expected unsupported mode notice, got {:?}",
                store.notice()
            );
        }

        // 2. Resuming a saved custom ACP session with Access::Yolo when the agent does NOT
        //    offer a bypass mode fails cleanly and never falsely reports Access::Yolo.
        //    Opening the same session in default mode reports Access::Default and omits
        //    Access::Yolo from live access_choices even when loadSession is true.
        {
            let index = dir.join("no-yolo-resume.json");
            let id = "antigravity:saved-custom";
            let row: ThreadRow = serde_json::from_value(json!({
                "id": id,
                "cwd": dir,
                "modelProvider": "acp:custom",
                "preview": "Saved custom conversation",
                "updatedAt": 100
            }))
            .unwrap();
            save_row(&index, &row, Some("custom"), 1).unwrap();

            let mut store = open_custom_store("no-yolo-resume.json");
            store.restore_requested_resume_access(id, Access::Yolo);
            store.antigravity_open(id).unwrap();
            let generation = store.agy_generation(id).unwrap();
            let init_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: init_id,
                        result: Ok(json!({
                            "protocolVersion": 1,
                            "agentCapabilities": {"loadSession": true}
                        })),
                    },
                }))
                .unwrap();
            let open_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: open_id,
                        result: Ok(json!({
                            "sessionId": "saved-custom",
                            "modes": {
                                "currentModeId": "default",
                                "availableModes": [{"id": "default"}, {"id": "plan"}]
                            }
                        })),
                    },
                }))
                .unwrap();
            assert!(!store.antigravity_has_live(id));
            assert_eq!(store.applied_access(Some(id)), None);
            assert!(
                store
                    .transcript(id)
                    .and_then(|t| t.error())
                    .is_some_and(|err| err.contains("does not offer the requested starting mode"))
            );

            // Reopen in Default: live session reports Default and does NOT synthesize YOLO.
            store.restore_requested_resume_access(id, Access::Default);
            store.antigravity_open(id).unwrap();
            let generation = store.agy_generation(id).unwrap();
            let init_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: init_id,
                        result: Ok(json!({
                            "protocolVersion": 1,
                            "agentCapabilities": {"loadSession": true}
                        })),
                    },
                }))
                .unwrap();
            let open_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: open_id,
                        result: Ok(json!({
                            "sessionId": "saved-custom",
                            "modes": {
                                "currentModeId": "default",
                                "availableModes": [{"id": "default"}, {"id": "plan"}]
                            }
                        })),
                    },
                }))
                .unwrap();
            assert_eq!(store.applied_access(Some(id)), Some(Access::Default));
            assert_eq!(
                store.session_access_choices(id),
                vec![Access::Default, Access::Plan]
            );
            assert!(store.set_access(id, Access::Yolo).is_err());
        }

        // 3. Agent offers a bypass mode (`bypassPermissions`) but does NOT confirm switching
        //    to it (returns `currentModeId: "default"`): must reject and never report YOLO.
        {
            let mut store = open_custom_store("unconfirmed-yolo.json");
            store.set_next_access(Access::Yolo);
            store
                .dispatch(Action::SendText(None, "unconfirmed bypass".into()))
                .unwrap();
            let generation = *store.agy().sessions.keys().next().unwrap();
            let init_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: init_id,
                        result: Ok(json!({"protocolVersion": 1, "agentCapabilities": {}})),
                    },
                }))
                .unwrap();
            let open_id = store.agy().sessions[&generation]
                .pending
                .as_ref()
                .unwrap()
                .0;
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: open_id,
                        result: Ok(json!({
                            "sessionId": "s-unconfirmed",
                            "modes": {
                                "currentModeId": "default",
                                "availableModes": [{"id": "default"}, {"id": "bypassPermissions"}]
                            }
                        })),
                    },
                }))
                .unwrap();
            // While Pending::StartMode(Access::Yolo) is in flight, applied_access is still Default, not Yolo!
            assert_eq!(
                store.applied_access(Some("antigravity:s-unconfirmed")),
                Some(Access::Default)
            );
            let (mode_req_id, ref pending_kind, _) =
                *store.agy().sessions[&generation].pending.as_ref().unwrap();
            assert!(matches!(pending_kind, Pending::StartMode(Access::Yolo, _)));
            store
                .antigravity_event(Event(EventKind::Pipe {
                    generation,
                    event: pipe::Event::Reply {
                        id: mode_req_id,
                        result: Ok(json!({"currentModeId": "default"})),
                    },
                }))
                .unwrap();
            assert!(store.agy().sessions.is_empty());
            assert_eq!(
                store.applied_access(Some("antigravity:s-unconfirmed")),
                None
            );
            assert!(
                store
                    .notice()
                    .is_some_and(|msg| msg.contains("did not confirm the requested mode"))
            );
        }

        // 4. Agent offers AND confirms a bypass mode (`bypassPermissions`):
        //    sends `session/set_mode` before the opening prompt, reports `Access::Yolo` only
        //    once confirmed, and supports live switching back to `Access::Default` over ACP.
        {
            let wire_dir = tempfile::tempdir().unwrap();
            crate::executable::write(
                &wire_dir.path().join("ox"),
                &format!("#!/bin/sh\n/bin/cat >/dev/null\necho '{settings}'\n"),
            );
            crate::executable::write(
                &wire_dir.path().join("yolo-acp-agent"),
                r#"#!/usr/bin/env python3
import json, sys

def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

current_mode = "default"
for raw in sys.stdin:
    frame = json.loads(raw)
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        send(id=req_id, result={"protocolVersion": 1, "agentCapabilities": {}})
    elif method == "session/new":
        send(id=req_id, result={
            "sessionId": "s-yolo-ok",
            "modes": {
                "currentModeId": current_mode,
                "availableModes": [{"id": "default"}, {"id": "bypassPermissions"}],
            },
        })
    elif method == "session/set_mode":
        current_mode = params["modeId"]
        send(id=req_id, result={})
    elif method == "session/prompt":
        assert current_mode == "bypassPermissions", f"prompt sent before bypass mode applied: {current_mode}"
        sid = params["sessionId"]
        send(method="session/update", params={
            "sessionId": sid,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"mode={current_mode}"},
            },
        })
        send(id=req_id, result={"stopReason": "end_turn"})
"#,
            );
            let (ev_tx, ev_rx) = std::sync::mpsc::channel();
            let mut store = Store::open_acp_profile(
                Profile {
                    project: wire_dir.path().to_path_buf(),
                    route: crate::runtime::Route::acp_profile("yolo"),
                    provider: "acp:yolo".into(),
                },
                "yolo".into(),
                crate::links::acp::AcpProfile {
                    command: "yolo-acp-agent".into(),
                    ..Default::default()
                },
                std::env::join_paths([wire_dir.path(), Path::new("/usr/bin"), Path::new("/bin")])
                    .unwrap(),
                wire_dir.path().join("ox"),
                wire_dir.path().join("yolo-sessions.json"),
                move |ev| {
                    let _ = ev_tx.send(ev);
                },
            )
            .unwrap();
            store.use_preferences_in(wire_dir.path().join("prefs"));
            store.set_next_access(Access::Yolo);
            store
                .dispatch(Action::SendText(None, "verify yolo".into()))
                .unwrap();

            let id = "antigravity:s-yolo-ok";
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(event) = ev_rx.recv_timeout(Duration::from_millis(50)) {
                    store.apply(event);
                    let _ = store.drain(vec![], Instant::now());
                }
                if store.transcript(id).is_some_and(|t| {
                    t.ready && t.verified && t.active_turn().is_none() && t.len() >= 2
                }) {
                    break;
                }
            }
            assert_eq!(store.applied_access(Some(id)), Some(Access::Yolo));
            assert_eq!(
                store.session_access_choices(id),
                vec![Access::Default, Access::Yolo]
            );

            // Live switch back to Default uses ACP session/set_mode without respawning.
            store.set_access(id, Access::Default).unwrap();
            while Instant::now() < deadline {
                if store.applied_access(Some(id)) == Some(Access::Default) {
                    break;
                }
                if let Ok(event) = ev_rx.recv_timeout(Duration::from_millis(50)) {
                    store.apply(event);
                    let _ = store.drain(vec![], Instant::now());
                }
            }
            assert_eq!(store.applied_access(Some(id)), Some(Access::Default));
        }
    }
}
