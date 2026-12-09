//! Route-owned stock OpenCode session state for an OX host I/O worker. The
//! private native session IDs and volatile stream stay on this side of the host wire.
mod ledger;
mod projection;

pub use projection::rebuild_reviews;

use super::{Decision, Error, Events, Hosted, Owner, Profile, Result, Session, asks::Answer};
use ledger::{Ledger, Record, Turn};
use ox_desk_core::runtime::Access;
use ox_desk_core::{
    host_protocol::{AskView, SessionOutcome, SessionView, Timeline},
    mentions::ImageInput,
    runtime::RequestId,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const RECENT_MESSAGES: usize = 50;
const MAX_PROMPT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Cancelling,
    Completed,
    Failed,
    Stopped,
}

impl Phase {
    fn outcome(self) -> Option<SessionOutcome> {
        match self {
            Self::Completed => Some(SessionOutcome::Completed),
            Self::Failed => Some(SessionOutcome::Failed),
            Self::Stopped => Some(SessionOutcome::Stopped),
            Self::Pending | Self::Cancelling => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub sequence: u64,
    pub phase: Phase,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub session: SessionView,
    pub transcript: Timeline,
    pub asks: Vec<AskView>,
    pub before: Option<String>,
    pub receipt: Option<Receipt>,
}

#[derive(Debug, Serialize)]
pub struct TranscriptPage {
    pub transcript: Timeline,
    pub before: Option<String>,
}

/// A turn [`RouteRuntime::begin`] recorded, or the receipt of one already sent.
pub enum Begun {
    Sent(Receipt),
    Ready(Recorded),
}

/// A recorded turn whose prompt stock has not been sent yet.
pub struct Recorded(Turn);

pub struct RouteRuntime {
    hosted: Hosted,
    owner: Owner,
    ledger: Ledger,
    sessions: HashMap<Uuid, Live>,
    context_window: Option<u64>,
    _lock: File,
}

struct Live {
    native: Session,
    tokens: HashMap<String, Uuid>,
    answered: HashSet<String>,
    cancel_tasks: HashSet<String>,
    usage: projection::SessionUsage,
}

impl Live {
    fn new(native: Session) -> Self {
        Self {
            native,
            tokens: HashMap::new(),
            answered: HashSet::new(),
            cancel_tasks: HashSet::new(),
            usage: projection::SessionUsage::default(),
        }
    }
}

const PREVIOUS_ROUTE_EXIT: std::time::Duration = std::time::Duration::from_secs(8);

impl RouteRuntime {
    /// `stock_clients` is the operator's options file (`stock_options::file`).
    pub fn start(
        ox: &Path,
        profile: Profile,
        path: &OsStr,
        stock_clients: Option<&Path>,
    ) -> Result<Self> {
        let ledger_path = profile.state_home().join("ox-host-sessions-v1.json");
        let owner = profile.owner().clone();
        let owner_key = owner.profile_key();
        // Keep registry ownership even if the managed child unexpectedly exits.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(profile.root().join("controller.lock"))?;
        // The route this host just closed holds the lock until its stock server has
        // exited, which `Process::drop` gives four seconds before it kills the group.
        // A route reopened in that window waits for it; another host holding the
        // lock for longer is still refused.
        let deadline = std::time::Instant::now() + PREVIOUS_ROUTE_EXIT;
        while let Err(error) = lock.try_lock() {
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::from(error).into());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let hosted = Hosted::start(ox, profile, path, stock_clients)?;
        hosted.adapter.question_requests()?;
        let ledger = Ledger::open(ledger_path, owner_key)?;
        let context_window =
            ox_desk_core::ports::ox::request::<std::collections::BTreeMap<String, u64>>(
                ox,
                path,
                ox_desk_core::settings_protocol::Request::ModelContexts,
            )
            .ok()
            .and_then(|windows| windows.get(owner.billing_alias()).copied())
            .filter(|&w| w > 0);
        Ok(Self {
            hosted,
            owner,
            ledger,
            sessions: HashMap::new(),
            context_window,
            _lock: lock,
        })
    }

    pub fn sessions(&self, owner: &Owner) -> Result<Vec<Uuid>> {
        self.check_owner(owner)?;
        Ok(self.ledger.ids())
    }

    pub fn catalog(&self, owner: &Owner) -> Result<Vec<(Uuid, SessionView, Option<Receipt>)>> {
        self.check_owner(owner)?;
        Ok(self
            .ledger
            .ids()
            .into_iter()
            .filter_map(|id| {
                let record = self.ledger.get(id)?;
                let receipt = record.turn.as_ref().map(Turn::receipt);
                Some((
                    id,
                    projection::session_view(id, record, true, false),
                    receipt,
                ))
            })
            .collect())
    }

    pub fn receipt(&self, owner: &Owner, id: Uuid) -> Result<Option<Receipt>> {
        self.check_owner(owner)?;
        Ok(self.record(id)?.turn.as_ref().map(Turn::receipt))
    }

    /// The OX host allocates this identifier before issuing a create action.
    pub fn create(
        &mut self,
        owner: &Owner,
        id: Uuid,
        title: &str,
        access: Option<Access>,
    ) -> Result<()> {
        self.check_owner(owner)?;
        if self.ledger.get(id).is_some() {
            return self.open(id).map(|_| ());
        }
        if id.is_nil() || title.is_empty() || title.len() > 1024 {
            return Err(Error::InvalidInput(
                "Invalid OpenCode host session ID or title",
            ));
        }
        let access = access.filter(|access| *access != Access::Default);
        let native = self.hosted.adapter.create(owner, title, access)?;
        self.ledger.put(
            id,
            Record {
                native: native.id().to_owned(),
                title: title.to_owned(),
                updated_at: now_millis() / 1000,
                turn: None,
                access,
            },
        )?;
        self.sessions.insert(id, Live::new(native));
        Ok(())
    }

    /// Give an idle session the rules of another preset. The registry records the
    /// preset only after stock took the rules.
    pub fn set_access(&mut self, owner: &Owner, id: Uuid, access: Access) -> Result<()> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        let mut record = self.record(id)?.clone();
        if record
            .turn
            .as_ref()
            .is_some_and(|turn| turn.phase.outcome().is_none())
        {
            return Err(Error::TurnInProgress);
        }
        self.hosted.adapter.set_access(owner, &native, access)?;
        record.access = (access != Access::Default).then_some(access);
        self.ledger.put(id, record)
    }

    /// Sends are serialized by OX per session. The writer uses the next
    /// sequence for a new operator intent and the same sequence for its retry.
    /// A sequence is fenced on disk before the asynchronous native POST.
    /// `context` is what OX tells the agent with this message. The agent reads
    /// it ahead of the text; the transcript does not show it.
    pub fn send(
        &mut self,
        owner: &Owner,
        id: Uuid,
        sequence: u64,
        text: &str,
        context: Option<&str>,
    ) -> Result<Receipt> {
        match self.begin(owner, id, sequence, text, context)? {
            Begun::Sent(receipt) => Ok(receipt),
            Begun::Ready(turn) => self.prompt(owner, id, &turn, text, context),
        }
    }

    /// Record a new turn before stock sees its prompt. A snapshot read now
    /// shows the turn as running, so a tool call the model makes in its first
    /// moments finds the session that made it.
    pub fn begin(
        &mut self,
        owner: &Owner,
        id: Uuid,
        sequence: u64,
        text: &str,
        context: Option<&str>,
    ) -> Result<Begun> {
        self.begin_with_images(owner, id, sequence, text, &[], context)
    }

    pub fn begin_with_images(
        &mut self,
        owner: &Owner,
        id: Uuid,
        sequence: u64,
        text: &str,
        images: &[ImageInput],
        context: Option<&str>,
    ) -> Result<Begun> {
        self.check_owner(owner)?;
        if (text.trim().is_empty() && images.is_empty()) || text.len() > MAX_PROMPT_BYTES {
            return Err(Error::InvalidInput("Invalid OpenCode prompt size"));
        }
        let native = self.open(id)?.native.clone();
        let old = self.record(id)?.turn.as_ref();
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        for image in images {
            hasher.update(b"\0img:");
            match image {
                ImageInput::File(path) => hasher.update(path.as_os_str().as_encoded_bytes()),
                ImageInput::Clipboard(mime, data) => {
                    hasher.update(mime.as_bytes());
                    hasher.update(b":");
                    hasher.update(data.as_bytes());
                }
                ImageInput::Document { name, data } => {
                    hasher.update(name.as_bytes());
                    hasher.update(b":");
                    hasher.update(data.as_bytes());
                }
            }
        }
        let digest = format!("{:x}", hasher.finalize());
        if let Some(turn) = old.filter(|turn| turn.sequence == sequence) {
            if turn.digest != digest {
                return Err(Error::ConflictingSend);
            }
            return Ok(Begun::Sent(turn.receipt()));
        }
        let previous = old.map_or(0, |turn| turn.sequence);
        if previous.checked_add(1) != Some(sequence) {
            return Err(Error::ConflictingSend);
        }
        if old.is_some_and(|turn| turn.phase.outcome().is_none())
            || !self.hosted.adapter.is_idle(owner, &native)?
            || !self
                .hosted
                .adapter
                .pending_turn(owner, &native, &HashSet::new())?
                .is_empty()
        {
            return Err(Error::TurnInProgress);
        }
        if let Some(context) = context {
            self.hosted.adapter.push_context(owner, &native, context)?;
        }
        let turn = Turn {
            sequence,
            digest,
            native_message: message_id(),
            phase: Phase::Pending,
        };
        self.store_turn(id, turn.clone())?;
        Ok(Begun::Ready(Recorded(turn)))
    }

    /// Send the prompt of a turn from [`RouteRuntime::begin`].
    pub fn prompt(
        &mut self,
        owner: &Owner,
        id: Uuid,
        recorded: &Recorded,
        text: &str,
        context: Option<&str>,
    ) -> Result<Receipt> {
        self.prompt_with_images(owner, id, recorded, text, &[], context)
    }

    pub fn prompt_with_images(
        &mut self,
        owner: &Owner,
        id: Uuid,
        Recorded(turn): &Recorded,
        text: &str,
        images: &[ImageInput],
        context: Option<&str>,
    ) -> Result<Receipt> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        if let Err(_error) = self.hosted.adapter.push_message(
            owner,
            &native,
            &turn.native_message,
            text,
            images,
            context,
        ) {
            // Stock has no idempotency guarantee for a repeated POST carrying
            // a messageID. Leave the receipt pending for reconciliation/Stop.
            return Err(Error::AmbiguousSend);
        }
        Ok(turn.receipt())
    }

    /// Fetch a history page, stepping down `limit` if a page with huge tool outputs
    /// exceeds `MAX_WIRE_BYTES` so large sessions stay openable instead of failing.
    fn history_adaptive(
        &self,
        owner: &Owner,
        native: &super::Session,
        mut limit: usize,
        before: Option<&str>,
    ) -> Result<super::HistoryPage> {
        loop {
            match self.hosted.adapter.history(owner, native, limit, before) {
                Err(Error::ResponseTooLarge) if limit > 1 => {
                    limit = (limit / 2).max(1);
                }
                result => return result,
            }
        }
    }

    /// Call after a live event or a lost stream. History and pending asks
    /// replace the host snapshot rather than replaying volatile native deltas.
    pub fn read(&mut self, owner: &Owner, id: Uuid) -> Result<Snapshot> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        let page = self.history_adaptive(owner, &native, RECENT_MESSAGES, None)?;
        let idle = self.hosted.adapter.is_idle(owner, &native)?;
        let mut record = self.record(id)?.clone();
        let asks = if let Some(turn) = record
            .turn
            .as_ref()
            .filter(|turn| turn.phase == Phase::Pending)
        {
            let tasks = projection::running_tasks(&page, &turn.native_message);
            let pending = self.hosted.adapter.pending_turn(owner, &native, &tasks)?;
            if idle
                && pending.is_empty()
                && let Some(turn) = &mut record.turn
                && let Some(phase) = projection::terminal(&page, &turn.native_message)
            {
                turn.phase = phase;
                self.store_turn(id, turn.clone())?;
                record.updated_at = self.record(id)?.updated_at;
            }
            let live = self.sessions.get_mut(&id).ok_or(Error::UnknownSession)?;
            projection::asks(id, record.turn.as_ref(), live, pending)
        } else {
            Vec::new()
        };
        let live = self.sessions.get_mut(&id).ok_or(Error::UnknownSession)?;
        Ok(projection::snapshot(
            id,
            record,
            page,
            idle,
            asks,
            &mut live.usage,
            self.context_window,
        ))
    }

    pub fn history(
        &mut self,
        owner: &Owner,
        id: Uuid,
        limit: usize,
        before: Option<&str>,
    ) -> Result<TranscriptPage> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        let page = self.history_adaptive(owner, &native, limit, before)?;
        let mut transcript = projection::timeline(&page);
        let live = self.sessions.get_mut(&id).ok_or(Error::UnknownSession)?;
        live.usage.record_page(&page, before.is_none());
        if let Some(usage) = live.usage.to_token_usage(self.context_window) {
            transcript.detail["usage"] = serde_json::json!(usage);
        }
        Ok(TranscriptPage {
            transcript,
            before: page.before,
        })
    }

    /// Subscribe before the initial read. A stream termination or reconnect
    /// always leads to a fresh read. `Events` belongs on its own I/O worker.
    pub fn events(&mut self, owner: &Owner, id: Uuid) -> Result<Events> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        self.hosted.adapter.events(owner, &native)
    }

    pub fn route_events(&self, owner: &Owner) -> Result<Events> {
        self.check_owner(owner)?;
        self.hosted.adapter.route_events(owner)
    }

    /// Translate an authenticated native event to an already opened host session.
    pub fn opened_session(&self, owner: &Owner, native: &str) -> Result<Option<Uuid>> {
        self.check_owner(owner)?;
        Ok(self
            .sessions
            .iter()
            .find_map(|(id, session)| (session.native.id() == native).then_some(*id)))
    }

    pub fn answer(
        &mut self,
        owner: &Owner,
        id: Uuid,
        request: &RequestId,
        token: &str,
        decision: Decision,
    ) -> Result<()> {
        self.answer_ask(owner, id, request, token, Answer::Permission(decision))
    }

    pub fn answer_question(
        &mut self,
        owner: &Owner,
        id: Uuid,
        request: &RequestId,
        token: &str,
        answers: Option<&[Vec<String>]>,
    ) -> Result<()> {
        self.answer_ask(owner, id, request, token, Answer::Question(answers))
    }

    fn answer_ask(
        &mut self,
        owner: &Owner,
        id: Uuid,
        request: &RequestId,
        token: &str,
        answer: Answer<'_>,
    ) -> Result<()> {
        self.check_owner(owner)?;
        let RequestId::Text(request) = request else {
            return Err(Error::UnknownPermission);
        };
        let message = self
            .record(id)?
            .turn
            .as_ref()
            .filter(|turn| turn.phase == Phase::Pending)
            .ok_or(Error::UnknownPermission)?
            .native_message
            .clone();
        let live = self.open(id)?;
        if !Uuid::parse_str(token)
            .ok()
            .is_some_and(|token| live.tokens.get(request) == Some(&token))
        {
            return Err(Error::UnknownPermission);
        }
        let native = live.native.clone();
        let page = self
            .hosted
            .adapter
            .history(owner, &native, RECENT_MESSAGES, None)?;
        let tasks = projection::running_tasks(&page, &message);
        let ask = self
            .hosted
            .adapter
            .pending_turn(owner, &native, &tasks)?
            .into_iter()
            .find(|ask| ask.id() == request)
            .ok_or(Error::UnknownPermission)?;
        ask.validate_answer(&answer)?;
        let live = self.sessions.get_mut(&id).ok_or(Error::UnknownSession)?;
        live.tokens.remove(request);
        live.answered.insert(request.clone());
        match self.hosted.adapter.answer_native(&ask, answer) {
            Err(Error::NativeStatus {
                status: StatusCode::NOT_FOUND,
                ..
            }) => Err(Error::UnknownPermission),
            result => result,
        }
    }

    /// Forget what this process holds for a session. Its registry record and native
    /// history stay, and the next open reconciles a turn left unfinished.
    pub fn close(&mut self, id: Uuid) {
        self.sessions.remove(&id);
    }

    /// The process group that writes every session of this route.
    pub fn writer_group(&self) -> u32 {
        self.hosted.process_group()
    }

    /// Fence the specific turn before interacting with stock. A late Stop
    /// from a replica cannot abort a newer turn in the same session.
    pub fn stop(&mut self, owner: &Owner, id: Uuid, sequence: u64) -> Result<Receipt> {
        self.check_owner(owner)?;
        let native = self.open(id)?.native.clone();
        let mut turn = self
            .record(id)?
            .turn
            .clone()
            .filter(|turn| turn.sequence == sequence)
            .ok_or(Error::ConflictingSend)?;
        if turn.phase.outcome().is_some() {
            return Ok(turn.receipt());
        }
        let page = self
            .hosted
            .adapter
            .history(owner, &native, RECENT_MESSAGES, None)?;
        let tasks = projection::running_tasks(&page, &turn.native_message);
        if turn.phase == Phase::Pending
            && self.hosted.adapter.is_idle(owner, &native)?
            && let Some(phase) = projection::terminal(&page, &turn.native_message)
            && self
                .hosted
                .adapter
                .pending_turn(owner, &native, &tasks)?
                .is_empty()
        {
            turn.phase = phase;
            self.store_turn(id, turn.clone())?;
            return Ok(turn.receipt());
        }
        turn.phase = Phase::Cancelling;
        self.store_turn(id, turn.clone())?;
        let live = self.sessions.get_mut(&id).ok_or(Error::UnknownSession)?;
        live.tokens.clear();
        live.answered.clear();
        live.cancel_tasks.extend(tasks);
        let cancel_tasks = live.cancel_tasks.clone();
        // prompt_async acknowledges a fork, which may not yet have entered
        // the native run-state registry. Abort against an initially idle
        // session can succeed and still let that fork start later.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.hosted.adapter.is_idle(owner, &native)? {
            let page = self
                .hosted
                .adapter
                .history(owner, &native, RECENT_MESSAGES, None)?;
            if projection::started(&page, &turn.native_message) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(Error::BlockedByCancellation);
            }
            thread::sleep(Duration::from_millis(25));
        }
        self.hosted
            .adapter
            .cancel_turn(owner, &native, &cancel_tasks)?;
        self.sessions
            .get_mut(&id)
            .ok_or(Error::UnknownSession)?
            .cancel_tasks
            .clear();
        turn.phase = Phase::Stopped;
        self.store_turn(id, turn.clone())?;
        Ok(turn.receipt())
    }

    fn check_owner(&self, owner: &Owner) -> Result<()> {
        if owner != &self.owner {
            return Err(Error::OwnerMismatch);
        }
        self.ledger.check()
    }

    fn record(&self, id: Uuid) -> Result<&Record> {
        self.ledger.get(id).ok_or(Error::UnknownSession)
    }

    fn store_turn(&mut self, id: Uuid, turn: Turn) -> Result<()> {
        let mut record = self.record(id)?.clone();
        record.updated_at = now_millis() / 1000;
        record.turn = Some(turn);
        self.ledger.put(id, record)
    }

    fn open(&mut self, id: Uuid) -> Result<&mut Live> {
        if !self.sessions.contains_key(&id) {
            let record = self.record(id)?;
            let native = self
                .hosted
                .adapter
                .reopen_registered(&self.owner, &record.native)?;
            if let Some(mut turn) = record
                .turn
                .clone()
                .filter(|turn| turn.phase.outcome().is_none())
            {
                // A new managed child cannot resume the old worker turn or
                // inherit its approval. Avoid replaying any uncertain POST.
                let page =
                    self.hosted
                        .adapter
                        .history(&self.owner, &native, RECENT_MESSAGES, None)?;
                turn.phase = if turn.phase == Phase::Cancelling {
                    Phase::Stopped
                } else {
                    projection::terminal(&page, &turn.native_message).unwrap_or(Phase::Stopped)
                };
                let tasks = projection::running_tasks(&page, &turn.native_message);
                self.hosted
                    .adapter
                    .cancel_turn(&self.owner, &native, &tasks)?;
                self.store_turn(id, turn)?;
            }
            self.sessions.insert(id, Live::new(native));
        }
        self.sessions.get_mut(&id).ok_or(Error::UnknownSession)
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as i64)
}

fn message_id() -> String {
    // Stable v1 orders same-millisecond records by ascending message ID. Its
    // timestamp occupies the high 36 bits of a six-byte, wrapping prefix.
    let encoded = (now_millis() as u64 * 4096) & 0xffff_ffff_ffff;
    format!(
        "msg_{encoded:012x}{}",
        &Uuid::new_v4().simple().to_string()[..14]
    )
}
