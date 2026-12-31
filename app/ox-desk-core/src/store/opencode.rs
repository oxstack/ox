//! Workbench projection for host-owned OpenCode sessions.
use super::{Connection, Profile, Store, ThreadRow, replica};
use crate::{
    actions::Action,
    asks::{Ask, Decision},
    changed::Changed,
    host_protocol::{AskView, SessionView, Timeline},
    links::Link,
    runtime::{Access, Billing, RequestId},
    transcript::Transcript,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::mpsc::SyncSender,
};

pub const PROVIDER: &str = "opencode";

const MAX_PROMPT_BYTES: usize = 1024 * 1024;

/// Native I/O stays off the host actor. This transport is internal to the host.
pub enum Command {
    Select(String),
    Send {
        /// None starts a new session.
        id: Option<String>,
        text: String,
        /// Attached inline/local images to send with this prompt.
        images: Vec<crate::mentions::ImageInput>,
        /// A new session starts with the rules of this preset, if any.
        access: Option<Access>,
        /// What OX tells the agent along with this message, such as who sent it and,
        /// on a session's first turn, how to use the OX tools and the memory brief.
        /// The agent reads it; the transcript does not show it.
        context: Option<String>,
    },
    SetAccess(String, Access),
    LoadOlder(String),
    Answer(String, RequestId, String, usize),
    AnswerQuestions(String, RequestId, String, Vec<Vec<String>>),
    Stop(String, u64),
    /// Stop the session's turn if one runs, then let go of it. Its history stays.
    End(String),
    /// Create a session with this title and start no turn in it: the
    /// destination of a session move.
    Reserve(String, Option<Access>),
}

#[derive(Debug)]
pub enum Event {
    Ready(Vec<SessionView>),
    /// The process group of the stock server that writes this route's sessions.
    Writer(u32),
    Snapshot {
        session: Box<SessionView>,
        transcript: Timeline,
        asks: Vec<AskView>,
        sequence: Option<u64>,
    },
    Finished {
        key: String,
        result: Result<Option<String>, String>,
    },
    StreamText {
        thread: String,
        part: String,
        delta: String,
    },
    StreamLost,
    Closed(String),
}

struct Pending {
    access: Option<String>,
    sending: Option<Option<String>>,
    submitted: Option<(String, Vec<crate::mentions::ImageInput>)>,
    loading_older: Option<String>,
    /// The worker or peer notice this send delivers, acknowledged when it finishes.
    notice: Option<u64>,
    /// The memory brief a new session's first turn carries.
    attachment: Option<crate::memory::Attachment>,
}

pub type Completion = (String, Result<Option<String>, String>);

pub struct Project {
    tx: SyncSender<(String, Command)>,
    pending: HashMap<String, Pending>,
    completed: Vec<Completion>,
    sessions: HashMap<String, SessionView>,
    timelines: HashMap<String, Timeline>,
    asks: HashMap<String, Vec<AskView>>,
    sequences: HashMap<String, u64>,
    volatile: HashMap<String, HashSet<String>>,
    /// Sessions a client opened or sent to, or that run a turn: the route's live
    /// sessions. They share one stock server, so ending one frees no process until
    /// the last is gone and the host closes the route.
    opened: HashSet<String>,
    /// Ends the route worker has not finished, by command key. A snapshot it
    /// read before the end must not list the session as live again.
    closing: HashMap<String, String>,
    /// The key of the client action the host is about to dispatch.
    next_key: Option<String>,
    /// Counts the keys of actions the host itself dispatches.
    host_keys: u64,
    writer: Option<u32>,
    /// Session moves reserving a destination session, by command key.
    reserving: HashMap<String, String>,
    /// Sessions a move is releasing, by command key.
    releasing: HashMap<String, String>,
    /// The draft the next send was made from, cleared only once stock accepts it.
    next_submitted: Option<(String, Vec<crate::mentions::ImageInput>)>,
    /// The `(last_finished, error)` pair already dismissed on a session, so later
    /// snapshots of the same failed turn do not restore its error banner or failed badge.
    dismissed_errors: HashMap<String, (Option<String>, String)>,
}

/// Prefixes the key of an action the host dispatched for itself: a worker launch, a
/// handoff, a notice. Its new session is reported through `take_opened` and leaves
/// the selection alone.
const HOST_KEY: &str = "host:";

impl Store {
    pub fn open_opencode(profile: Profile, tx: SyncSender<(String, Command)>) -> Self {
        Self::with_link(
            profile,
            Link::OpenCode(Box::new(Project {
                tx,
                pending: HashMap::new(),
                completed: Vec::new(),
                sessions: HashMap::new(),
                timelines: HashMap::new(),
                asks: HashMap::new(),
                sequences: HashMap::new(),
                volatile: HashMap::new(),
                opened: HashSet::new(),
                closing: HashMap::new(),
                next_key: None,
                host_keys: 0,
                writer: None,
                reserving: HashMap::new(),
                releasing: HashMap::new(),
                next_submitted: None,
                dismissed_errors: HashMap::new(),
            })),
        )
    }

    pub(crate) fn is_opencode(&self) -> bool {
        matches!(self.link, Link::OpenCode(_))
    }

    fn opencode(&self) -> &Project {
        let Link::OpenCode(project) = &self.link else {
            unreachable!("OpenCode link required")
        };
        project
    }

    fn opencode_mut(&mut self) -> &mut Project {
        let Link::OpenCode(project) = &mut self.link else {
            unreachable!("OpenCode link required")
        };
        project
    }

    fn opencode_opened(&mut self, id: &str) {
        if self.opencode_mut().opened.insert(id.to_owned()) {
            self.ended_threads.remove(id);
            self.changed.mark(Changed::THREADS);
        }
    }

    pub(super) fn opencode_live(&self) -> Vec<String> {
        self.opencode().opened.iter().cloned().collect()
    }

    pub(super) fn opencode_has_live(&self, id: &str) -> bool {
        self.opencode().opened.contains(id)
    }

    /// Let go of one session. The route worker stops its turn first if one runs.
    pub(super) fn opencode_end(&mut self, id: &str) -> io::Result<()> {
        if !self.opencode_has_live(id) {
            return Err(io::Error::other("This session has no live process to end."));
        }
        self.opencode_end_as(id, format!("end:{id}"))
    }

    fn opencode_end_as(&mut self, id: &str, key: String) -> io::Result<()> {
        self.opencode()
            .tx
            .try_send((key.clone(), Command::End(id.to_owned())))
            .map_err(|_| io::Error::other("OpenCode is busy or offline"))?;
        let project = self.opencode_mut();
        project.closing.insert(key, id.to_owned());
        project.opened.remove(id);
        // The next open reads the session again from the first snapshot.
        project.timelines.remove(id);
        project.sequences.remove(id);
        project.volatile.remove(id);
        if project.asks.remove(id).is_some() {
            self.asks.retain(|ask| ask.thread.as_deref() != Some(id));
            self.changed.mark(Changed::ASK);
        }
        if let Some(t) = self.transcripts.get_mut(id) {
            t.ready = false;
            t.verified = false;
            t.active_turn = None;
            self.changed.transcript(id);
        }
        self.ended_threads.insert(id.to_owned());
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    pub fn opencode_has_pending(&self, key: &str) -> bool {
        self.opencode().pending.contains_key(key)
    }

    pub fn take_opencode_completions(&mut self) -> Vec<Completion> {
        std::mem::take(&mut self.opencode_mut().completed)
    }

    pub(super) fn opencode_sending(&self, id: Option<&str>) -> bool {
        self.opencode().pending.values().any(|p| {
            p.sending
                .as_ref()
                .is_some_and(|owner| owner.as_deref() == id)
        })
    }

    pub(super) fn opencode_pending_turn(&self) -> bool {
        self.is_opencode()
            && self
                .opencode()
                .pending
                .values()
                .any(|p| p.sending.is_some())
    }

    pub(super) fn opencode_changing_access(&self, id: &str) -> bool {
        self.opencode()
            .pending
            .values()
            .any(|p| p.access.as_deref() == Some(id))
    }

    pub(super) fn opencode_can_send(&self, id: Option<&str>) -> bool {
        self.state == Connection::Ready
            && !self.opencode_sending(id)
            && id.is_none_or(|id| {
                !self.moving_threads.contains(id)
                    && self.transcripts.get(id).is_some_and(|transcript| {
                        transcript.ready
                            && self.opencode().sessions.get(id).is_some_and(|session| {
                                match (session.status.as_str(), transcript.active_turn()) {
                                    ("idle" | "failed", None) => true,
                                    ("running", Some(_)) => {
                                        self.profile.route.runtime == crate::runtime::Runtime::Oxa
                                    }
                                    _ => false,
                                }
                            })
                    })
                    && !self
                        .asks
                        .iter()
                        .any(|ask| ask.thread.as_deref() == Some(id))
            })
    }

    pub(super) fn opencode_writer(&self) -> Option<u32> {
        self.opencode().writer
    }

    /// The session has no turn of its own yet. A moved session's first turn
    /// carries the conversation it continues.
    pub fn opencode_is_blank(&self, id: &str) -> bool {
        self.is_opencode()
            && self
                .opencode()
                .timelines
                .get(id)
                .is_some_and(|timeline| timeline.items.is_empty())
    }

    /// Reserve a session in the chosen target checkout. No turn starts in it;
    /// the first one a person sends after the move carries the transferred context.
    pub fn prepare_opencode_move_writer(
        &mut self,
        operation: String,
        title: String,
        access: Option<Access>,
    ) -> io::Result<()> {
        if !self.is_opencode() || self.state != Connection::Ready {
            return Err(io::Error::other(
                "Open the target OpenCode route before preparing a move.",
            ));
        }
        if self
            .opencode()
            .reserving
            .values()
            .any(|active| active == &operation)
        {
            return Ok(());
        }
        if let Some(thread) = self.prepared_move_writers.get(&operation).cloned() {
            self.finish_move_writer_preparation(&operation, Ok(thread));
            return Ok(());
        }
        let key = format!("move:{operation}");
        self.opencode()
            .tx
            .try_send((key.clone(), Command::Reserve(title, access)))
            .map_err(|_| io::Error::other("OpenCode is busy or offline"))?;
        self.opencode_mut().reserving.insert(key, operation);
        Ok(())
    }

    /// Let go of an idle session for a move. The stock server keeps serving the
    /// route's other sessions, and this one receives no further input.
    pub(super) fn release_opencode_writer_for_move(&mut self, id: &str) -> io::Result<()> {
        if self
            .opencode()
            .releasing
            .values()
            .any(|active| active == id)
        {
            return Ok(());
        }
        if !self.opencode_has_live(id) {
            self.complete_move_writer_release(id, Ok(()));
            return Ok(());
        }
        let key = format!("move-release:{id}");
        self.opencode_end_as(id, key.clone())?;
        self.opencode_mut().releasing.insert(key, id.to_owned());
        Ok(())
    }

    /// Name the client action the next `dispatch` carries, so its completion is
    /// acknowledged under that key.
    pub fn opencode_key(&mut self, key: &str) {
        self.opencode_mut().next_key = Some(key.to_owned());
    }

    pub fn opencode_forget_key(&mut self) {
        if let Link::OpenCode(project) = &mut self.link {
            project.next_key = None;
            project.next_submitted = None;
        }
    }

    /// `dispatch` for this link: under the key the host named, or one of its own.
    pub(crate) fn opencode_dispatch(&mut self, action: Action) -> io::Result<()> {
        let project = self.opencode_mut();
        let key = project.next_key.take().unwrap_or_else(|| {
            project.host_keys += 1;
            format!("{HOST_KEY}{}", project.host_keys)
        });
        self.dispatch_opencode(&key, action)
    }

    /// A new session is being created and has not reported its identity yet.
    pub(super) fn opencode_opening(&self) -> bool {
        self.is_opencode() && self.opencode_sending(None)
    }

    pub(super) fn opencode_access(&self, id: &str) -> Option<Access> {
        serde_json::from_value(self.opencode().sessions.get(id)?.detail["access"].clone()).ok()
    }

    /// The next send was made from this draft. It is cleared when stock
    /// accepts the send, if nobody edited it meanwhile.
    pub fn opencode_submitted(&mut self, draft: String) {
        self.opencode_submitted_draft(draft, Vec::new());
    }

    /// The next send was made from this draft text and attached images. Both
    /// are cleared when stock accepts the send, if nobody edited them meanwhile.
    pub fn opencode_submitted_draft(
        &mut self,
        draft: String,
        images: Vec<crate::mentions::ImageInput>,
    ) {
        self.opencode_mut().next_submitted = Some((draft, images));
    }

    /// Sessions whose end the route worker has not confirmed. Until it has,
    /// their turn may still call the OX tools.
    pub fn opencode_ending(&self) -> Vec<String> {
        if !self.is_opencode() {
            return Vec::new();
        }
        self.opencode().closing.values().cloned().collect()
    }

    pub fn dispatch_opencode(&mut self, key: &str, action: Action) -> io::Result<()> {
        let submitted = self.opencode_mut().next_submitted.take();
        let mut pending = Pending {
            access: None,
            sending: None,
            submitted,
            loading_older: None,
            notice: None,
            attachment: None,
        };
        let command = match action {
            Action::NewDraft => {
                self.new_session();
                self.changed.mark(Changed::CONNECTION);
                return Ok(());
            }
            Action::DraftEdit(id, text) => {
                self.edit(id.as_deref(), text);
                return Ok(());
            }
            Action::DismissNotice => {
                self.dismiss_notice();
                return Ok(());
            }
            Action::DismissError(id) => {
                self.dismiss_error(&id);
                return Ok(());
            }
            Action::OpenCatalogRow(row) => Command::Select(row.id),
            Action::SelectThread(id) => Command::Select(id),
            Action::LoadOlder(id) => {
                if self.catalog.get(&id).is_some()
                    && self
                        .transcript(&id)
                        .is_some_and(|t| t.loading || !t.has_older())
                {
                    return Ok(());
                }
                pending.loading_older = Some(id.clone());
                Command::LoadOlder(id)
            }
            Action::Stop(id) => {
                let sequence = self
                    .opencode()
                    .sequences
                    .get(&id)
                    .copied()
                    .ok_or_else(|| io::Error::other("No OpenCode turn is available to stop"))?;
                Command::Stop(id, sequence)
            }
            Action::AnswerAsk(id, choice) => {
                let (thread, ask) = self.opencode_ask(&id)?;
                if choice >= ask.choices.len() {
                    return Err(io::Error::other("Invalid OpenCode approval choice"));
                }
                Command::Answer(thread.clone(), id, ask.token.clone(), choice)
            }
            Action::AnswerOpenCodeQuestions(id, answers) => {
                let (thread, ask) = self.opencode_ask(&id)?;
                if ask.questions.is_empty() {
                    return Err(io::Error::other("OpenCode questions are no longer pending"));
                }
                Command::AnswerQuestions(thread.clone(), id, ask.token.clone(), answers)
            }
            Action::Submit(id) => {
                let text = self.draft(id.as_deref()).to_owned();
                let images = self.draft_images(id.as_deref()).to_vec();
                pending.submitted = Some((text.clone(), images.clone()));
                self.opencode_send(&mut pending, id, text, images)
            }
            Action::SendText(id, text) => self.opencode_send(&mut pending, id, text, Vec::new()),
            Action::SendImages(id, text, images) => {
                self.opencode_send(&mut pending, id, text, images)
            }
            // The carried conversation is one delimited block ahead of the request.
            Action::InjectHandoff(text, _) => {
                self.opencode_send(&mut pending, None, text, Vec::new())
            }
            Action::SetNextAccess(access) => {
                self.set_next_access(access);
                self.changed.mark(Changed::CONNECTION);
                return Ok(());
            }
            Action::SetAccess(id, access) => {
                if !self.can_apply_access(&id)
                    || !Access::choices(self.profile.route.runtime).contains(&access)
                {
                    return Err(io::Error::other(
                        "Permissions cannot be changed for this thread right now",
                    ));
                }
                if self.opencode_access(&id) == Some(access) {
                    return Ok(());
                }
                pending.access = Some(id.clone());
                Command::SetAccess(id, access)
            }
            Action::EndSession(id) | Action::ForceEndSession(id) => {
                return self.opencode_end(&id);
            }
            _ => {
                return Err(io::Error::other(
                    "This action is unavailable for hosted OpenCode",
                ));
            }
        };
        let runtime = self.profile.route.runtime.name();
        if self.state != Connection::Ready {
            return Err(io::Error::other(format!(
                "{runtime} is connecting or offline"
            )));
        }
        match &command {
            Command::Send {
                id: owner,
                text,
                images,
                ..
            } => {
                if !self.can_send(owner.as_deref()) {
                    return Err(io::Error::other(format!(
                        "Open this {runtime} session before sending, or wait for its current turn"
                    )));
                }
                if (text.trim().is_empty() && images.is_empty()) || text.len() > MAX_PROMPT_BYTES {
                    return Err(io::Error::other(format!("Invalid {runtime} prompt size")));
                }
                if images
                    .iter()
                    .any(|img| matches!(img, crate::mentions::ImageInput::Document { .. }))
                {
                    return Err(io::Error::other(
                        "Upload files through the OX session host.",
                    ));
                }
            }
            Command::Select(id)
            | Command::LoadOlder(id)
            | Command::Stop(id, _)
            | Command::SetAccess(id, _)
            | Command::Answer(id, ..)
            | Command::AnswerQuestions(id, ..)
                if self.catalog.get(id).is_none() =>
            {
                return Err(io::Error::other(format!(
                    "{runtime} session is absent from this host route"
                )));
            }
            _ => (),
        }
        let select = match &command {
            Command::Select(id) => Some(id.clone()),
            _ => None,
        };
        self.opencode()
            .tx
            .try_send((key.into(), command))
            .map_err(|_| io::Error::other("OpenCode is busy or offline"))?;
        if let Some(id) = select {
            self.opencode_opened(&id);
            self.selected = Some(id);
        }
        if let Some(Some(id)) = &pending.sending {
            self.opencode_opened(&id.clone());
        }
        if pending.sending == Some(None) {
            // The new session took the mode chosen for it.
            self.next_preset = None;
        }
        if let Some(owner) = &pending.sending {
            pending.notice = self.worker_notice_id();
            self.opencode_send_changed(owner.as_deref());
        }
        if let Some(id) = &pending.loading_older {
            self.mark_loading(id);
            self.changed.transcript(id);
        }
        if let Some(id) = &pending.access {
            self.changed.transcript(id);
        }
        self.opencode_mut().pending.insert(key.into(), pending);
        Ok(())
    }

    /// A message for a session, with what OX tells the agent along with it.
    fn opencode_send(
        &self,
        pending: &mut Pending,
        id: Option<String>,
        text: String,
        images: Vec<crate::mentions::ImageInput>,
    ) -> Command {
        pending.sending = Some(id.clone());
        let (context, attachment) = if id.is_none() {
            self.first_turn_context()
        } else {
            (self.sender_context(), None)
        };
        pending.attachment = attachment;
        Command::Send {
            access: id.is_none().then(|| self.next_access()).flatten(),
            id,
            text,
            images,
            context: context.map(|context| format!("<ox-context>\n{context}\n</ox-context>")),
        }
    }

    fn opencode_ask(&self, id: &RequestId) -> io::Result<(&String, &AskView)> {
        self.opencode()
            .asks
            .iter()
            .find_map(|(thread, asks)| {
                asks.iter()
                    .find(|ask| &ask.id == id)
                    .map(|ask| (thread, ask))
            })
            .ok_or_else(|| io::Error::other("OpenCode request is no longer pending"))
    }

    fn opencode_send_changed(&mut self, owner: Option<&str>) {
        if let Some(id) = owner {
            self.changed.transcript(id);
        }
        self.changed.mark(Changed::THREADS | Changed::CONNECTION);
    }

    pub(super) fn opencode_event(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Ready(rows) => {
                for row in rows {
                    self.opencode_row(row);
                }
                self.state = Connection::Ready;
                self.changed.mark(Changed::CONNECTION);
            }
            Event::Snapshot {
                session,
                transcript,
                asks,
                sequence,
            } => {
                if let Some(sequence) = sequence {
                    self.opencode_mut()
                        .sequences
                        .insert(session.id.clone(), sequence);
                }
                self.opencode_snapshot(*session, transcript, asks)?;
            }
            Event::Writer(group) => self.opencode_mut().writer = Some(group),
            Event::Finished { key, result } => {
                if let Some(operation) = self.opencode_mut().reserving.remove(&key) {
                    let result = result.and_then(|id| {
                        id.ok_or_else(|| "OpenCode did not report the reserved session.".to_owned())
                    });
                    if let Ok(id) = &result {
                        self.moving_threads.insert(id.clone());
                        if self.unpublished_move_writers.insert(id.clone()) {
                            self.unpublished_stamp = super::catalog::fresh_stamp();
                        }
                        self.prepared_move_writers
                            .insert(operation.clone(), id.clone());
                    }
                    self.finish_move_writer_preparation(&operation, result);
                } else if let Some(id) = self.opencode_mut().releasing.remove(&key) {
                    self.opencode_mut().closing.remove(&key);
                    self.complete_move_writer_release(&id, result.map(|_| ()));
                } else if let Some(pending) = self.opencode_mut().pending.remove(&key) {
                    if let Some(id) = &pending.loading_older
                        && let Some(t) = self.transcripts.get_mut(id)
                        && t.loading
                    {
                        t.loading = false;
                        self.changed.transcript(id);
                    }
                    if let Some(id) = &pending.access {
                        self.changed.transcript(id);
                        if key.starts_with(HOST_KEY)
                            && let Err(error) = &result
                        {
                            self.notice = Some(error.clone());
                            self.changed.mark(Changed::NOTICE);
                        }
                    }
                    if let Some(notice) = pending.notice {
                        self.worker_notice_receipts.push(if result.is_ok() {
                            super::WorkerNoticeReceipt::Accepted(notice)
                        } else {
                            super::WorkerNoticeReceipt::Rejected(notice)
                        });
                    }
                    if let Some(owner) = pending.sending {
                        if let Some((submitted_text, submitted_images)) = &pending.submitted
                            && result.is_ok()
                            && self.draft(owner.as_deref()) == submitted_text
                            && self.draft_images(owner.as_deref()) == submitted_images.as_slice()
                        {
                            self.drafts.remove(&owner);
                            self.changed.mark(Changed::DRAFT);
                        }
                        self.opencode_send_changed(owner.as_deref());
                    }
                    if let Ok(Some(id)) = &result {
                        if let Some(attachment) = pending.attachment {
                            self.remember_memory_attachment(id, attachment);
                        }
                        self.opencode_opened(id);
                        if key.starts_with(HOST_KEY) {
                            self.host_opened = Some(id.clone());
                        } else {
                            self.selected = Some(id.clone());
                        }
                    }
                    self.opencode_mut().completed.push((key, result));
                } else if let Some(id) = self.opencode_mut().closing.remove(&key)
                    && let Err(error) = result
                {
                    // Stock did not confirm the end: the session is still live,
                    // and its turn may still run. Read it again.
                    self.ended_threads.remove(&id);
                    self.opencode_mut().opened.insert(id.clone());
                    let _ = self
                        .opencode()
                        .tx
                        .try_send((format!("{HOST_KEY}reread"), Command::Select(id.clone())));
                    self.notice = Some(format!("OpenCode could not end the session: {error}"));
                    self.changed
                        .mark(Changed::THREADS | Changed::CONNECTION | Changed::NOTICE);
                }
            }
            Event::StreamText {
                thread,
                part,
                delta,
            } => {
                self.opencode_stream_text(thread, part, delta, std::time::Instant::now());
            }
            Event::StreamLost => {
                self.opencode_reset_streams()?;
            }
            Event::Closed(reason) => {
                self.opencode_reset_streams()?;
                self.state = Connection::Closed(reason.clone());
                self.asks.clear();
                self.opencode_mut().asks.clear();
                self.opencode_mut().opened.clear();
                self.opencode_mut().closing.clear();
                self.opencode_mut().writer = None;
                let reserving = std::mem::take(&mut self.opencode_mut().reserving);
                for operation in reserving.into_values() {
                    self.finish_move_writer_preparation(&operation, Err(reason.clone()));
                }
                // The host confirms a release the route did not answer from the
                // exit of the stock server's process group.
                let releasing = std::mem::take(&mut self.opencode_mut().releasing);
                for id in releasing.into_values() {
                    self.complete_move_writer_release(&id, Err(reason.clone()));
                }
                for (id, t) in &mut self.transcripts {
                    t.active_turn = None;
                    t.ready = false;
                    t.verified = false;
                    self.changed.transcript(id);
                }
                let pending = std::mem::take(&mut self.opencode_mut().pending);
                // The route closed before it answered. Whether the turn started
                // is unknown, so the host reconciles the notice against history.
                self.opencode_mut()
                    .completed
                    .extend(pending.into_keys().map(|key| (key, Err(reason.clone()))));
                self.changed
                    .mark(Changed::CONNECTION | Changed::THREADS | Changed::ASK);
            }
        }
        Ok(())
    }

    fn opencode_stream_text(
        &mut self,
        thread: String,
        part: String,
        delta: String,
        now: std::time::Instant,
    ) {
        use crate::transcript::DeltaTarget;
        // Oxa snapshots and deltas are ordered by one stdio stream. OpenCode
        // snapshots come from a separate poll and can already include a delta.
        let ordered = self.profile.route.runtime == crate::runtime::Runtime::Oxa;
        let Some((turn, append)) = self.opencode().timelines.get(&thread).and_then(|timeline| {
            let active = timeline.detail["active"].as_str()?;
            timeline
                .items
                .iter()
                .rev()
                .find(|item| item.id == part && item.role == "assistant" && item.turn == active)
                .map(|item| (item.turn.clone(), ordered || item.text.is_empty()))
        }) else {
            return;
        };
        let Some(transcript) = self.transcripts.get_mut(&thread) else {
            return;
        };
        let sampled = transcript.measure_delta(&turn, &part, DeltaTarget::Agent, &delta, now);
        if sampled || append {
            self.changed.transcript_content(&thread);
        }
        if !append {
            // Reconciliation already supplies the transcript text. The SSE
            // fragments still describe live output and keep the rate current.
            return;
        }
        transcript.observe_delta(turn, part.clone(), DeltaTarget::Agent, delta);
        self.opencode_mut()
            .volatile
            .entry(thread)
            .or_default()
            .insert(part);
    }

    fn opencode_reset_streams(&mut self) -> io::Result<()> {
        for transcript in self.transcripts.values_mut() {
            transcript.clear_output_rate();
        }
        let pending = std::mem::take(&mut self.opencode_mut().volatile);
        for (thread, parts) in pending {
            self.opencode_reset_parts(&thread, &parts)?;
        }
        Ok(())
    }

    fn opencode_reset_parts(&mut self, thread: &str, parts: &HashSet<String>) -> io::Result<()> {
        let authoritative: Vec<_> = self
            .opencode()
            .timelines
            .get(thread)
            .into_iter()
            .flat_map(|timeline| {
                timeline
                    .items
                    .iter()
                    .filter(|item| parts.contains(&item.id))
                    .cloned()
            })
            .collect();
        let Some(t) = self.transcripts.get_mut(thread) else {
            return Ok(());
        };
        for mut item in authoritative {
            let key = crate::transcript::ItemKey {
                turn: item.turn.clone(),
                item: item.id.clone(),
            };
            if let Some(entry) = t.entry(&key)
                && let crate::transcript::item::Item::AgentMessage { text, .. } = &entry.item
                && text != &item.text
            {
                item.revision = entry.revision + 1;
                replica::apply_item(t, item)?;
                self.changed.transcript(thread);
            }
        }
        Ok(())
    }

    pub(in crate::store) fn opencode_dismiss_error(&mut self, id: &str, dismissed: Option<String>) {
        let turn = self
            .transcripts
            .get(id)
            .and_then(|t| t.last_finished.clone())
            .or_else(|| {
                self.opencode().timelines.get(id).and_then(|timeline| {
                    timeline.detail["last_finished"].as_str().map(str::to_owned)
                })
            })
            .or_else(|| {
                self.opencode()
                    .sessions
                    .get(id)
                    .and_then(SessionView::last_result)
                    .map(|result| result.turn)
            });
        let error = dismissed.or_else(|| {
            self.opencode()
                .timelines
                .get(id)
                .and_then(|timeline| timeline.detail["error"].as_str().map(str::to_owned))
        });
        if let Some(error) = error {
            self.opencode_mut()
                .dismissed_errors
                .insert(id.to_owned(), (turn, error));
        } else if self
            .opencode()
            .sessions
            .get(id)
            .is_some_and(|session| session.status == "failed")
        {
            self.opencode_mut()
                .dismissed_errors
                .insert(id.to_owned(), (turn, String::new()));
        }
        if let Some(timeline) = self.opencode_mut().timelines.get_mut(id)
            && timeline.detail.get("error").is_some_and(|v| !v.is_null())
        {
            timeline.detail["error"] = Value::Null;
        }
        if let Some(session) = self.opencode_mut().sessions.get_mut(id)
            && session.status == "failed"
        {
            session.status = "idle".into();
            self.catalog_revision += 1;
            self.changed.mark(Changed::THREADS);
        }
    }

    fn opencode_row(&mut self, mut session: SessionView) {
        let id = session.id.clone();
        if session.status == "running" {
            self.opencode_mut().dismissed_errors.remove(&id);
        } else if session.status == "failed"
            && let Some((dismissed_turn, _)) = self.opencode().dismissed_errors.get(&id).cloned()
        {
            let incoming_turn = session.last_result().map(|result| result.turn);
            if incoming_turn == dismissed_turn {
                session.status = "idle".into();
            } else {
                self.opencode_mut().dismissed_errors.remove(&id);
            }
        }
        if self.opencode().sessions.get(&id) == Some(&session) {
            return;
        }
        self.catalog.insert(ThreadRow {
            id: id.clone(),
            cwd: self.profile.project.clone(),
            model_provider: self.profile.provider.clone(),
            name: Some(session.title.clone()),
            updated_at: session.updated_at,
            model: match &self.profile.route.billing {
                Billing::Api(alias) => Some(alias.clone()),
                Billing::Subscription => None,
            },
            worker: false,
            parent_thread_id: None,
            agent_nickname: None,
            preview: String::new(),
            generated_title: None,
            status: None,
            unread: false,
            activity_order: 0,
        });
        self.opencode_mut().sessions.insert(id, session);
        self.catalog_revision += 1;
        self.changed.mark(Changed::THREADS);
    }

    fn opencode_snapshot(
        &mut self,
        mut session: SessionView,
        mut timeline: Timeline,
        asks: Vec<AskView>,
    ) -> io::Result<()> {
        let id = session.id.clone();
        if timeline.detail["active"].is_string() {
            self.opencode_mut().dismissed_errors.remove(&id);
        } else if let Some((dismissed_turn, dismissed_error)) =
            self.opencode().dismissed_errors.get(&id).cloned()
        {
            let incoming_turn = timeline.detail["last_finished"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| session.last_result().map(|result| result.turn));
            let incoming_error = timeline.detail["error"].as_str().map(str::to_owned);
            let same_error = incoming_turn == dismissed_turn
                && (dismissed_error.is_empty()
                    || incoming_error.as_deref() == Some(dismissed_error.as_str()));
            if same_error {
                if timeline.detail.get("error").is_some_and(|v| !v.is_null()) {
                    timeline.detail["error"] = Value::Null;
                }
                if session.status == "failed" {
                    session.status = "idle".into();
                }
            } else if incoming_error.is_some() || incoming_turn != dismissed_turn {
                self.opencode_mut().dismissed_errors.remove(&id);
            }
        }
        if !timeline.detail["active"].is_string()
            && let Some(parts) = self.opencode_mut().volatile.remove(&id)
        {
            self.opencode_reset_parts(&id, &parts)?;
        }
        let last_result = session.last_result();
        // A turn the host found running, such as one from before a restart, is live
        // without any client having opened it.
        if timeline.detail["active"].is_string()
            && !self
                .opencode()
                .closing
                .values()
                .any(|closing| closing == &id)
        {
            self.opencode_opened(&id);
        }
        self.opencode_row(session);
        let old = self
            .opencode_mut()
            .timelines
            .remove(&id)
            .unwrap_or_default();
        let detail_changed = old.detail != timeline.detail;
        let same_order = old.items.len() <= timeline.items.len()
            && old
                .items
                .iter()
                .zip(&timeline.items)
                .all(|(a, b)| a.id == b.id && a.turn == b.turn);
        let prepended =
            if !same_order && !old.items.is_empty() && timeline.items.len() > old.items.len() {
                let added = timeline.items.len() - old.items.len();
                timeline.items[added..]
                    .iter()
                    .zip(&old.items)
                    .all(|(a, b)| a.id == b.id && a.turn == b.turn)
                    .then_some(added)
            } else {
                None
            };
        let moved = self.moved_history.contains_key(&id);
        let prepare = |item: &crate::host_protocol::TimelineItem, t: &Transcript| {
            let mut update = item.clone();
            // A moved session's first turn carried the conversation it
            // continues, which the moved history above it already shows.
            if moved
                && update.role == "user"
                && let Some((_, request)) = crate::handoff::split_claude_turn(&update.text)
            {
                let request = request.to_owned();
                let source = update
                    .detail
                    .pointer("/UserMessage/source")
                    .and_then(|value| serde_json::from_value(value.clone()).ok());
                update.detail = json!(crate::transcript::item::Item::UserMessage {
                    source,
                    content: vec![crate::transcript::item::Content {
                        text: Some(request.clone()),
                        path: None,
                    }],
                });
                update.text = request;
            }
            let key = crate::transcript::ItemKey {
                turn: update.turn.clone(),
                item: update.id.clone(),
            };
            update.revision = t.entry(&key).map_or(1, |old| old.revision + 1);
            update
        };
        let mut changed_timeline = detail_changed;
        if let Some(added) = prepended {
            changed_timeline = true;
            let t = self.transcripts.entry(id.clone()).or_default();
            let earlier: Vec<_> = timeline.items[..added]
                .iter()
                .map(|item| prepare(item, t))
                .collect();
            replica::prepend_items(t, earlier)?;
            for (index, item) in timeline.items[added..].iter().enumerate() {
                if old.items.get(index) != Some(item) {
                    let update = prepare(item, t);
                    replica::apply_item(t, update)?;
                }
            }
            if detail_changed {
                replica::apply_meta(t, timeline.detail.clone());
            }
        } else if !same_order {
            changed_timeline = true;
            let t = self.transcripts.entry(id.clone()).or_default();
            let old_len = t.len();
            *t = Transcript::default();
            self.changed.replace_transcript(&id);
            for item in &timeline.items {
                let update = prepare(item, t);
                replica::apply_item(t, update)?;
            }
            t.host_history_replaced(old_len);
            replica::apply_meta(t, timeline.detail.clone());
        } else {
            // Single pass over `timeline.items`: avoid the redundant top-level
            // `old != timeline` deep comparison when only tail items changed.
            let mut items_changed = false;
            for (index, item) in timeline.items.iter().enumerate() {
                if old.items.get(index) != Some(item) {
                    items_changed = true;
                    let t = self.transcripts.entry(id.clone()).or_default();
                    let update = prepare(item, t);
                    replica::apply_item(t, update)?;
                }
            }
            changed_timeline |= items_changed;
            if changed_timeline && detail_changed {
                let t = self.transcripts.entry(id.clone()).or_default();
                replica::apply_meta(t, timeline.detail.clone());
            }
        }
        if changed_timeline {
            let t = self.transcripts.entry(id.clone()).or_default();
            t.last_result = last_result;
            self.changed.transcript(&id);
        } else if let Some(t) = self.transcripts.get_mut(&id)
            && t.last_result != last_result
        {
            t.last_result = last_result;
            self.changed.transcript(&id);
        }
        self.opencode_mut().timelines.insert(id.clone(), timeline);
        if self
            .opencode()
            .asks
            .get(&id)
            .map(Vec::as_slice)
            .unwrap_or_default()
            != asks
        {
            self.asks.retain(|ask| ask.thread.as_deref() != Some(&id));
            self.asks.extend(asks.iter().map(as_ask));
            self.opencode_mut().asks.insert(id, asks);
            self.changed.mark(Changed::ASK);
        }
        Ok(())
    }

    pub(super) fn opencode_session_view(&self, row: &ThreadRow) -> SessionView {
        let id = row.id.as_str();
        let mut session = self
            .opencode()
            .sessions
            .get(id)
            .cloned()
            .unwrap_or_else(|| SessionView {
                id: id.to_owned(),
                title: row.title().into(),
                status: "idle".into(),
                parent: None,
                updated_at: row.updated_at,
                capabilities: Vec::new(),
                detail: json!({}),
            });
        session.capabilities.extend([
            crate::host_protocol::FLEET_CAPABILITY.into(),
            crate::host_protocol::EVIDENCE_BOARD_CAPABILITY.into(),
            crate::host_protocol::SIDE_CHAT_CAPABILITY.into(),
            crate::host_protocol::REVIEW_GUIDE_CAPABILITY.into(),
            crate::host_protocol::EXECUTION_PLANNER_CAPABILITY.into(),
            crate::host_protocol::MEMORY_FRESHNESS_CAPABILITY.into(),
            crate::host_protocol::PORTABLE_TASK_CAPABILITY.into(),
        ]);
        session.capabilities.push("open".into());
        session
            .capabilities
            .push(crate::host_protocol::OUTBOX_DEDUPE.into());
        session
            .capabilities
            .push(crate::host_protocol::PROMPT_QUEUE_CAPABILITY.into());
        if self.can_change_access(id) {
            session.capabilities.push("access".into());
            if self.can_queue_access(id) {
                session.capabilities.push("queue_access".into());
            }
        }
        session.detail["queued_access"] = json!(self.queued_access(id));
        if self.opencode_has_live(id) {
            session.capabilities.push("end".into());
        } else if self.is_ended(id) {
            session.capabilities.push("ended".into());
        }
        if self.can_send(Some(id)) {
            if self.can_steer(id) {
                session.capabilities.push("steer".into());
            }
            session
                .capabilities
                .extend(["send".into(), "attach_file".into()]);
            if self.profile.route.runtime == crate::runtime::Runtime::OpenCode {
                session.capabilities.push("attach_image".into());
            }
            session.capabilities.push("mention".into());
        }
        if self.state == Connection::Ready
            && matches!(session.status.as_str(), "running" | "needs_input")
        {
            session.capabilities.push("stop".into());
        }
        session.detail["row"] = json!(row);
        session.detail["route"] = json!(self.profile.route);
        session.detail["options"] = json!(self.options(Some(id)));
        session.detail["sending"] = json!(self.opencode_sending(Some(id)));
        self.session_mission_projection(id, self.transcript(id))
            .stamp_into_detail(&mut session.detail);
        self.apply_host_annotation(&mut session);
        session
    }
}

fn as_ask(view: &AskView) -> Ask {
    let decisions = view
        .choices
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let mut decision = Decision::new(label.clone(), Value::Null);
            decision.detail = view.choice_details.get(index).cloned().flatten();
            decision
        })
        .collect::<Vec<_>>();
    let lock_screen = view
        .lock_screen
        .and_then(|pair| pair.validate(decisions.len(), view.questions.len()));
    Ask {
        reply_as_message: false,
        elicit_fields: Vec::new(),
        command: view.command.clone(),
        id: view.id.clone(),
        thread: view.thread.clone(),
        turn: view.turn.clone(),
        item: view.item.clone(),
        title: view.title.clone(),
        detail: view.detail.clone(),
        questions: view.questions.clone(),
        decisions,
        lock_screen,
        secret: view.secret.clone().map(Box::new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        host_protocol::{Scope, TimelineItem},
        runtime::Runtime,
    };

    #[test]
    fn losing_the_native_feed_discards_only_unpersisted_text() {
        let route = Runtime::OpenCode.route(Some("api/model".into()));
        let scope = Scope {
            project: "/fixture".into(),
            route,
        };
        let (tx, _commands) = std::sync::mpsc::sync_channel(1);
        let mut store = Store::open_opencode(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "opencode".into(),
            },
            tx,
        );
        let snapshot = |text: &str, active: Option<&str>| Event::Snapshot {
            session: Box::new(SessionView {
                id: "thread".into(),
                title: "Thread".into(),
                parent: None,
                status: if active.is_some() { "running" } else { "idle" }.into(),
                updated_at: 1,
                capabilities: Vec::new(),
                detail: json!({ "owned": true }),
            }),
            transcript: Timeline {
                detail: json!({"active": active, "ready": true}),
                items: vec![TimelineItem {
                    turn: "turn".into(),
                    id: "part".into(),
                    role: "assistant".into(),
                    text: text.into(),
                    revision: 0,
                    detail: Value::Null,
                }],
                ..Default::default()
            },
            asks: Vec::new(),
            sequence: Some(1),
        };
        let partial = || Event::StreamText {
            thread: "thread".into(),
            part: "part".into(),
            delta: "first".into(),
        };
        let display = |store: &Store| {
            store.host_snapshot(&scope).transcripts["thread"].items[0]
                .text
                .clone()
        };
        store.opencode_event(snapshot("", Some("turn"))).unwrap();
        store.opencode_event(partial()).unwrap();
        store.opencode_event(snapshot("", Some("turn"))).unwrap();
        assert_eq!(
            display(&store),
            "first",
            "unchanged authority preserves the temporary prefix"
        );
        store.opencode_event(Event::StreamLost).unwrap();
        assert_eq!(display(&store), "");
        store.opencode_event(partial()).unwrap();
        store
            .opencode_event(snapshot("first restored", Some("turn")))
            .unwrap();
        store.opencode_event(Event::Ready(vec![])).unwrap();
        let now = std::time::Instant::now();
        store.drain(vec![], now);
        for tick in 0..=2 {
            store.opencode_stream_text(
                "thread".into(),
                "part".into(),
                "an SSE fragment".into(),
                now + std::time::Duration::from_millis(500 * tick),
            );
        }
        let settled = now + std::time::Duration::from_secs(1);
        assert_eq!(
            display(&store),
            "first restored",
            "the authoritative reply must not gain duplicate text"
        );
        assert_eq!(store.drain(vec![], settled).dirty_threads(), &["thread"]);
        assert!(store.take_output_sample("thread", settled).is_some());
        store
            .opencode_event(snapshot("first restored", None))
            .unwrap();
        store.opencode_event(Event::StreamLost).unwrap();
        assert_eq!(display(&store), "first restored");
        store.opencode_event(partial()).unwrap();
        assert_eq!(
            display(&store),
            "first restored",
            "late fragments cannot change a finished turn"
        );
    }

    fn fixture() -> (Store, Scope, std::sync::mpsc::Receiver<(String, Command)>) {
        let scope = Scope {
            project: "/fixture".into(),
            route: Runtime::OpenCode.route(Some("api/model".into())),
        };
        let (tx, commands) = std::sync::mpsc::sync_channel(8);
        let mut store = Store::open_opencode(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "opencode".into(),
            },
            tx,
        );
        store.opencode_event(Event::Ready(Vec::new())).unwrap();
        (store, scope, commands)
    }

    fn idle(id: &str, items: Vec<TimelineItem>) -> Event {
        Event::Snapshot {
            session: Box::new(SessionView {
                id: id.into(),
                title: "Thread".into(),
                parent: None,
                status: "idle".into(),
                updated_at: 1,
                capabilities: Vec::new(),
                detail: json!({ "owned": true }),
            }),
            transcript: Timeline {
                detail: json!({"active": null, "ready": true}),
                items,
                ..Default::default()
            },
            asks: Vec::new(),
            sequence: None,
        }
    }

    fn user(text: &str) -> TimelineItem {
        TimelineItem {
            turn: "turn".into(),
            id: "user".into(),
            role: "user".into(),
            text: text.into(),
            revision: 0,
            detail: json!(crate::transcript::item::Item::UserMessage {
                source: None,
                content: vec![crate::transcript::item::Content {
                    text: Some(text.into()),
                    path: None,
                }],
            }),
        }
    }

    fn opened(store: &mut Store, commands: &std::sync::mpsc::Receiver<(String, Command)>) {
        store.opencode_event(idle("thread", Vec::new())).unwrap();
        store
            .opencode_dispatch(Action::SelectThread("thread".into()))
            .unwrap();
        let (select, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key: select,
                result: Ok(None),
            })
            .unwrap();
    }

    #[test]
    fn an_ending_session_stays_a_possible_tool_caller_until_stock_confirms_the_end() {
        let (mut store, _, commands) = fixture();
        opened(&mut store, &commands);
        store
            .dispatch_opencode("end", Action::EndSession("thread".into()))
            .unwrap();
        let (key, _) = commands.recv().unwrap();
        assert_eq!(store.opencode_ending(), ["thread"]);
        store
            .opencode_event(Event::Finished {
                key,
                result: Ok(None),
            })
            .unwrap();
        assert!(store.opencode_ending().is_empty());
        assert!(store.is_ended("thread"));
    }

    #[test]
    fn a_failed_end_keeps_the_session_live_and_reads_it_again() {
        let (mut store, _, commands) = fixture();
        opened(&mut store, &commands);
        store
            .dispatch_opencode("end", Action::EndSession("thread".into()))
            .unwrap();
        let (key, _) = commands.recv().unwrap();
        assert!(store.is_ended("thread"));
        store
            .opencode_event(Event::Finished {
                key,
                result: Err("stock did not stop".into()),
            })
            .unwrap();
        assert!(!store.is_ended("thread") && store.opencode_has_live("thread"));
        assert!(store.opencode_ending().is_empty());
        assert!(
            store
                .notice()
                .is_some_and(|n| n.contains("stock did not stop"))
        );
        assert!(matches!(commands.try_recv(), Ok((_, Command::Select(id))) if id == "thread"));
    }

    #[test]
    fn a_submitted_draft_is_cleared_only_when_stock_accepts_the_send() {
        let (mut store, _, commands) = fixture();
        opened(&mut store, &commands);
        store.edit(Some("thread"), "request".into());
        store.opencode_submitted("request".into());
        store
            .dispatch_opencode(
                "refused",
                Action::SendText(Some("thread".into()), "carried".into()),
            )
            .unwrap();
        let (key, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key,
                result: Err("refused".into()),
            })
            .unwrap();
        assert_eq!(store.draft(Some("thread")), "request");
        store.opencode_submitted("request".into());
        store
            .dispatch_opencode(
                "accepted",
                Action::SendText(Some("thread".into()), "carried".into()),
            )
            .unwrap();
        let (key, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key,
                result: Ok(None),
            })
            .unwrap();
        assert_eq!(store.draft(Some("thread")), "");
    }

    #[test]
    fn a_move_releases_one_session_and_waits_for_the_route_to_let_go() {
        let (mut store, _, commands) = fixture();
        store.opencode_event(Event::Writer(4242)).unwrap();
        store.opencode_event(idle("thread", Vec::new())).unwrap();
        store
            .opencode_dispatch(Action::SelectThread("thread".into()))
            .unwrap();
        let (select, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key: select,
                result: Ok(None),
            })
            .unwrap();
        assert_eq!(store.move_writer_group("thread"), Some(4242));
        assert!(store.can_send(Some("thread")));

        store.release_writer_for_move("thread").unwrap();
        let (key, command) = commands.recv().unwrap();
        assert!(matches!(command, Command::End(id) if id == "thread"));
        assert!(store.take_move_writer_releases().is_empty());
        // A repeated request while the route answers sends nothing more.
        store.opencode_event(idle("thread", Vec::new())).unwrap();
        assert!(
            !store.can_send(Some("thread")),
            "a moving session takes no input"
        );
        store
            .opencode_event(Event::Finished {
                key,
                result: Ok(None),
            })
            .unwrap();
        assert_eq!(
            store.take_move_writer_releases(),
            [crate::store::MoveWriterRelease {
                thread: "thread".into(),
                result: Ok(()),
            }]
        );
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn a_closed_route_does_not_confirm_a_release_it_never_answered() {
        let (mut store, _, commands) = fixture();
        store.opencode_event(idle("thread", Vec::new())).unwrap();
        store
            .opencode_dispatch(Action::SelectThread("thread".into()))
            .unwrap();
        let (select, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key: select,
                result: Ok(None),
            })
            .unwrap();
        store.release_writer_for_move("thread").unwrap();
        store.opencode_event(Event::Closed("gone".into())).unwrap();
        assert_eq!(
            store.take_move_writer_releases(),
            [crate::store::MoveWriterRelease {
                thread: "thread".into(),
                result: Err("gone".into()),
            }]
        );
        assert_eq!(store.move_writer_group("thread"), None);
    }

    #[test]
    fn a_move_destination_is_reserved_without_a_turn_and_hidden_until_it_is_enabled() {
        let (mut store, scope, commands) = fixture();
        store
            .prepare_opencode_move_writer("move".into(), "Moved".into(), Some(Access::Workspace))
            .unwrap();
        // The same reservation asked twice creates one session.
        store
            .prepare_opencode_move_writer("move".into(), "Moved".into(), Some(Access::Workspace))
            .unwrap();
        let (key, command) = commands.recv().unwrap();
        assert!(matches!(
            command,
            Command::Reserve(title, Some(Access::Workspace)) if title == "Moved"
        ));
        assert!(commands.try_recv().is_err());
        store.opencode_event(idle("target", Vec::new())).unwrap();
        store
            .opencode_event(Event::Finished {
                key,
                result: Ok(Some("target".into())),
            })
            .unwrap();
        assert_eq!(
            store.take_move_writer_preparations(),
            [crate::store::MoveWriterPreparation {
                operation: "move".into(),
                result: Ok("target".into()),
            }]
        );
        assert!(store.host_snapshot(&scope).sessions.is_empty());
        assert!(
            store.take_opened().is_none(),
            "a reservation is no new session to announce"
        );
        assert!(store.enable_prepared_move_writer("move", "target"));
        assert_eq!(store.host_snapshot(&scope).sessions[0].id, "target");
        assert!(store.opencode_is_blank("target"));

        // Its first turn carried the conversation it continues, which the moved
        // history above it already shows.
        store.show_moved_history("target", Vec::new(), None);
        let turn = "<ox-handoff>\ncarried\n</ox-handoff>\n\ncontinue here";
        let mut input = user(turn);
        input.detail["UserMessage"]["source"] = json!("person");
        store.opencode_event(idle("target", vec![input])).unwrap();
        assert!(!store.opencode_is_blank("target"));
        let shown = &store.host_snapshot(&scope).transcripts["target"];
        assert_eq!(shown.items.last().unwrap().text, "continue here");
        assert_eq!(
            shown.items.last().unwrap().detail["UserMessage"]["source"],
            "person"
        );
    }

    #[test]
    fn a_failed_reservation_reports_its_reason() {
        let (mut store, _, commands) = fixture();
        store
            .prepare_opencode_move_writer("move".into(), "Moved".into(), None)
            .unwrap();
        let (key, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key,
                result: Err("refused".into()),
            })
            .unwrap();
        assert_eq!(
            store.take_move_writer_preparations(),
            [crate::store::MoveWriterPreparation {
                operation: "move".into(),
                result: Err("refused".into()),
            }]
        );
    }

    #[test]
    fn a_host_launch_opens_a_session_in_its_mode_without_taking_the_selection() {
        let (mut store, _, commands) = fixture();
        store
            .opencode_dispatch(Action::SetNextAccess(Access::ReadOnly))
            .unwrap();
        assert_eq!(store.next_access(), Some(Access::ReadOnly));
        store
            .dispatch(Action::InjectHandoff(
                "block and request".into(),
                Vec::new(),
            ))
            .unwrap();
        assert!(store.opening_thread());
        let (key, command) = commands.recv().unwrap();
        assert!(matches!(
            command,
            Command::Send { id: None, text, access: Some(Access::ReadOnly), .. }
                if text == "block and request"
        ));
        store.opencode_event(idle("opened", Vec::new())).unwrap();
        store
            .opencode_event(Event::Finished {
                key,
                result: Ok(Some("opened".into())),
            })
            .unwrap();
        assert_eq!(store.take_opened().as_deref(), Some("opened"));
        assert_eq!(store.selected(), None);
        assert!(!store.opening_thread());
    }

    #[test]
    fn a_notice_is_acknowledged_when_the_route_accepts_or_refuses_it() {
        let (mut store, _, commands) = fixture();
        store.opencode_event(idle("thread", Vec::new())).unwrap();
        store
            .opencode_dispatch(Action::SelectThread("thread".into()))
            .unwrap();
        let (select, _) = commands.recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key: select,
                result: Ok(None),
            })
            .unwrap();
        for (id, result, expected) in [
            (7, Ok(None), crate::store::WorkerNoticeReceipt::Accepted(7)),
            (
                8,
                Err("busy".to_owned()),
                crate::store::WorkerNoticeReceipt::Rejected(8),
            ),
        ] {
            store
                .dispatch_as(
                    Action::SendText(Some("thread".into()), "notice".into()),
                    crate::surface::Sender::PeerNotice { id },
                )
                .unwrap();
            let (key, _) = commands.recv().unwrap();
            assert!(store.take_worker_notice_receipts().is_empty());
            store
                .opencode_event(Event::Finished { key, result })
                .unwrap();
            assert_eq!(store.take_worker_notice_receipts(), [expected]);
        }
    }

    #[test]
    fn dismissing_an_opencode_error_clears_failed_status_until_the_next_failure() {
        let (mut store, scope, _commands) = fixture();
        let failed = |turn: &str, message: &str| {
            let session = SessionView {
                id: "thread".into(),
                title: "Session".into(),
                status: "failed".into(),
                parent: None,
                updated_at: 1,
                capabilities: vec![],
                detail: json!({
                    "owned": true,
                    "last_result": {
                        "turn": turn,
                        "completed_at": 1,
                        "outcome": "failed"
                    }
                }),
            };
            let transcript = Timeline {
                items: vec![],
                detail: json!({
                    "active": null,
                    "last_finished": turn,
                    "error": message,
                    "ready": true
                }),
                ..Timeline::default()
            };
            Event::Snapshot {
                session: Box::new(session),
                transcript,
                asks: vec![],
                sequence: None,
            }
        };

        store
            .opencode_event(failed("turn-1", "OpenCode reported a turn failure."))
            .unwrap();
        assert_eq!(
            store.transcript("thread").unwrap().error(),
            Some("OpenCode reported a turn failure.")
        );
        assert_eq!(store.host_snapshot(&scope).sessions[0].status, "failed");

        store
            .dispatch(Action::DismissError("thread".into()))
            .unwrap();
        assert_eq!(store.transcript("thread").unwrap().error(), None);
        assert_eq!(store.host_snapshot(&scope).sessions[0].status, "idle");

        // Repeated snapshots and list refreshes for the same failed turn stay dismissed.
        store
            .opencode_event(failed("turn-1", "OpenCode reported a turn failure."))
            .unwrap();
        assert_eq!(store.transcript("thread").unwrap().error(), None);
        assert_eq!(store.host_snapshot(&scope).sessions[0].status, "idle");

        store
            .opencode_event(Event::Ready(vec![SessionView {
                id: "thread".into(),
                title: "Session".into(),
                status: "failed".into(),
                parent: None,
                updated_at: 1,
                capabilities: vec![],
                detail: json!({
                    "owned": true,
                    "last_result": {
                        "turn": "turn-1",
                        "completed_at": 1,
                        "outcome": "failed"
                    }
                }),
            }]))
            .unwrap();
        assert_eq!(store.host_snapshot(&scope).sessions[0].status, "idle");

        // A later failed turn shows again.
        store
            .opencode_event(failed("turn-2", "OpenCode reported a turn failure."))
            .unwrap();
        assert_eq!(
            store.transcript("thread").unwrap().error(),
            Some("OpenCode reported a turn failure.")
        );
        assert_eq!(store.host_snapshot(&scope).sessions[0].status, "failed");
    }

    #[test]
    fn load_older_emits_incremental_earlier_changes_and_guards_duplicates() {
        let (mut store, scope, commands) = fixture();
        let make_item = |turn: &str, id: &str, text: &str| TimelineItem {
            turn: turn.into(),
            id: id.into(),
            role: "assistant".into(),
            text: text.into(),
            detail: json!({"update": false}),
            revision: 1,
        };
        let snapshot = |items: Vec<TimelineItem>, older: bool| Event::Snapshot {
            session: Box::new(SessionView {
                id: "thread".into(),
                title: "Session".into(),
                status: "idle".into(),
                parent: None,
                updated_at: 1,
                capabilities: vec![],
                detail: json!({"owned": true}),
            }),
            transcript: Timeline {
                items,
                detail: json!({"active": null, "ready": true, "loading": false, "older": older}),
                ..Timeline::default()
            },
            asks: vec![],
            sequence: None,
        };

        // Initial tail snapshot (newest page)
        let t3 = make_item("t3", "m3", "newest");
        store
            .opencode_event(snapshot(vec![t3.clone()], true))
            .unwrap();
        let _ = std::mem::take(&mut store.changed);
        let mut projected = store.host_snapshot(&scope);

        // Dispatch LoadOlder twice while in flight; only one Command::LoadOlder should queue.
        store
            .dispatch_opencode("k1", Action::LoadOlder("thread".into()))
            .unwrap();
        assert!(store.transcript("thread").unwrap().is_loading());
        store
            .dispatch_opencode("k2", Action::LoadOlder("thread".into()))
            .unwrap();
        assert!(
            matches!(commands.try_recv(), Ok((k, Command::LoadOlder(id))) if k == "k1" && id == "thread")
        );
        assert!(
            commands.try_recv().is_err(),
            "duplicate LoadOlder must be suppressed while loading"
        );

        // Page 1 arrives: must project as Change::Earlier, NOT Change::Transcript, and increment prepended.
        let t2 = make_item("t2", "m2", "middle");
        store
            .opencode_event(snapshot(vec![t2.clone(), t3.clone()], true))
            .unwrap();
        store
            .opencode_event(Event::Finished {
                key: "k1".into(),
                result: Ok(None),
            })
            .unwrap();
        let changed = std::mem::take(&mut store.changed);
        let changes = store.host_project(&scope, &changed, &mut projected);
        assert!(
            changes.iter().any(|c| matches!(c, crate::host_protocol::Change::Earlier { thread, items } if thread == "thread" && items.len() == 1 && items[0].id == "m2")),
            "expected Change::Earlier for page 1, got: {changes:?}"
        );
        assert!(
            !changes
                .iter()
                .any(|c| matches!(c, crate::host_protocol::Change::Transcript { .. })),
            "must not emit full Change::Transcript on LoadOlder"
        );
        let prepended_1 = store.transcript("thread").unwrap().prepended();
        assert_eq!(prepended_1, 1);

        // Page 2 arrives: prepended must increase monotonically so scroll anchoring never jumps.
        store
            .dispatch_opencode("k3", Action::LoadOlder("thread".into()))
            .unwrap();
        assert!(matches!(commands.try_recv(), Ok((k, Command::LoadOlder(_))) if k == "k3"));
        let t1 = make_item("t1", "m1", "oldest");
        store
            .opencode_event(snapshot(vec![t1, t2, t3], false))
            .unwrap();
        store
            .opencode_event(Event::Finished {
                key: "k3".into(),
                result: Ok(None),
            })
            .unwrap();
        let changed = std::mem::take(&mut store.changed);
        let changes = store.host_project(&scope, &changed, &mut projected);
        assert!(
            changes.iter().any(|c| matches!(c, crate::host_protocol::Change::Earlier { thread, items } if thread == "thread" && items.len() == 1 && items[0].id == "m1")),
            "expected Change::Earlier for page 2, got: {changes:?}"
        );
        assert_eq!(store.transcript("thread").unwrap().prepended(), 2);
        assert!(!store.transcript("thread").unwrap().has_older());
    }

    #[test]
    fn opencode_advertises_mentions_and_attachments_and_sends_images() {
        let route = Runtime::OpenCode.route(Some("api/model".into()));
        let scope = Scope {
            project: "/project".into(),
            route: route.clone(),
        };
        let (tx, commands) = std::sync::mpsc::sync_channel(8);
        let mut store = Store::open_opencode(
            Profile {
                project: scope.project.clone(),
                route,
                provider: "opencode".into(),
            },
            tx,
        );
        store.opencode_event(Event::Ready(vec![])).unwrap();
        let state = store.host_snapshot(&scope);
        for cap in ["start", "access", "attach_file", "attach_image", "mention"] {
            assert!(
                state.capabilities.iter().any(|c| c == cap),
                "missing scope cap {cap} in {:?}",
                state.capabilities
            );
        }

        let image = crate::mentions::ImageInput::Clipboard(
            "image/png".into(),
            "data:image/png;base64,AQID".into(),
        );
        // Image-only prompt is accepted for OpenCode.
        store
            .dispatch_opencode(
                "img-key",
                Action::SendImages(None, String::new(), vec![image.clone()]),
            )
            .unwrap();
        let (key, cmd) = commands.try_recv().unwrap();
        assert_eq!(key, "img-key");
        match cmd {
            Command::Send {
                id, text, images, ..
            } => {
                assert_eq!(id, None);
                assert!(text.is_empty());
                assert_eq!(images, vec![image]);
            }
            _ => panic!("expected Command::Send"),
        }

        // Deferred draft submission (e.g. after YOLO approval) clears both text and images once accepted.
        store
            .opencode_event(Event::Finished {
                key: "img-key".into(),
                result: Ok(Some("ses-1".into())),
            })
            .unwrap();
        let deferred_img = crate::mentions::ImageInput::Clipboard(
            "image/png".into(),
            "data:image/png;base64,BAUG".into(),
        );
        store.edit(None, "run in yolo".into());
        store.attach_image(None, deferred_img.clone());
        store.opencode_submitted_draft("run in yolo".into(), vec![deferred_img.clone()]);
        store
            .dispatch_opencode(
                "yolo-img",
                Action::SendImages(None, "run in yolo".into(), vec![deferred_img]),
            )
            .unwrap();
        let _ = commands.try_recv().unwrap();
        store
            .opencode_event(Event::Finished {
                key: "yolo-img".into(),
                result: Ok(Some("ses-2".into())),
            })
            .unwrap();
        assert_eq!(store.draft(None), "");
        assert!(store.draft_images(None).is_empty());
    }

    #[test]
    fn store_answer_and_answer_questions_dispatch_through_opencode() {
        let (mut store, _scope, commands) = fixture();
        let session = SessionView {
            id: "thread".into(),
            title: "Worker".into(),
            parent: None,
            status: "waiting".into(),
            updated_at: 100,
            capabilities: vec![],
            detail: json!({}),
        };

        let approval_id = RequestId::Text("perm-1".into());
        let question_id = RequestId::Text("q-1".into());
        let asks = vec![
            AskView {
                changes: Vec::new(),
                id: approval_id.clone(),
                token: "tok-perm".into(),
                thread: Some("thread".into()),
                turn: None,
                item: None,
                title: "Approve tool".into(),
                detail: "Run command".into(),
                choices: vec!["Allow once".into(), "Deny".into()],
                choice_details: vec![None, None],
                command: None,
                lock_screen: None,
                questions: vec![],
                held_for_parent: false,
                secret: None,
            },
            AskView {
                changes: Vec::new(),
                id: question_id.clone(),
                token: "tok-q".into(),
                thread: Some("thread".into()),
                turn: None,
                item: None,
                title: "Pick options".into(),
                detail: String::new(),
                choices: vec![],
                choice_details: vec![],
                command: None,
                lock_screen: None,
                secret: None,
                questions: vec![
                    crate::asks::Question {
                        id: "q1".into(),
                        question: "Which target?".into(),
                        header: "Target".into(),
                        is_other: true,
                        is_secret: false,
                        multi_select: true,
                        options: Some(vec![
                            crate::asks::Choice {
                                label: "North, East".into(),
                                description: String::new(),
                            },
                            crate::asks::Choice {
                                label: "South".into(),
                                description: String::new(),
                            },
                        ]),
                    },
                    crate::asks::Question {
                        id: "q2".into(),
                        question: "Optional note?".into(),
                        header: "Note".into(),
                        is_other: true,
                        is_secret: false,
                        multi_select: false,
                        options: None,
                    },
                ],
                held_for_parent: false,
            },
        ];
        store
            .opencode_event(Event::Snapshot {
                session: Box::new(session),
                transcript: Timeline {
                    items: vec![],
                    detail: json!({"ready": true}),
                    ..Timeline::default()
                },
                asks,
                sequence: Some(1),
            })
            .unwrap();

        // Store::answer dispatches Command::Answer on OpenCode without removing asks prematurely.
        store.answer(&approval_id, 0).unwrap();
        match commands.try_recv().expect("approval command") {
            (_, Command::Answer(thread, id, token, choice)) => {
                assert_eq!(thread, "thread");
                assert_eq!(id, approval_id);
                assert_eq!(token, "tok-perm");
                assert_eq!(choice, 0);
            }
            other => panic!(
                "expected Command::Answer, got {:?}",
                std::mem::discriminant(&other.1)
            ),
        }
        assert_eq!(store.asks().len(), 2);

        // Wrong answer count is rejected cleanly.
        assert!(
            store
                .answer_questions(&question_id, &["North, East".into()])
                .is_err()
        );

        // Store::answer_questions converts values via structured_answer and dispatches Command::AnswerQuestions.
        store
            .answer_questions(&question_id, &["North, East, South".into(), " ".into()])
            .unwrap();
        match commands.try_recv().expect("question command") {
            (_, Command::AnswerQuestions(thread, id, token, answers)) => {
                assert_eq!(thread, "thread");
                assert_eq!(id, question_id);
                assert_eq!(token, "tok-q");
                assert_eq!(
                    answers,
                    vec![
                        vec!["North, East".to_owned(), "South".to_owned()],
                        Vec::<String>::new(),
                    ]
                );
            }
            other => panic!(
                "expected Command::AnswerQuestions, got {:?}",
                std::mem::discriminant(&other.1)
            ),
        }
        assert_eq!(store.asks().len(), 2);
    }
}
