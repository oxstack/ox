//! Connection state and outstanding requests for the new workbench.
//! Each instance belongs to one project and billing route.
use crate::{
    asks::Ask,
    changed::Changed,
    codex::{
        frame::{Frame, RequestId},
        notice::Notification,
        reply::Reply,
        request::Call,
    },
    links::{Link, LinkEvent},
    transcript::Transcript,
};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

pub mod antigravity;
pub mod claude;
mod moves;
pub mod opencode;
mod projection;
pub mod replica;
mod titles;
pub use crate::runtime::Route;

/// What the session switch for commands on linked hosts needs from the other
/// host, shown beside the switch so it is never a control with no way forward.
pub const LINKED_SHELL_SETUP: [&str; 2] = [
    "A linked host must allow commands first: there, Settings → Remote access → Another OX host → Run commands,",
    "then link it here under Settings → Hosts. For a host already linked, turn on Allow commands for this host there.",
];
pub use moves::{MoveWriterPreparation, MoveWriterRelease};
pub use replica::PortablePreflightState;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Profile {
    pub project: PathBuf,
    pub route: Route,
    pub provider: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Connection {
    #[default]
    Connecting,
    SignInRequired,
    Ready,
    Closed(String),
}

#[derive(serde::Serialize)]
struct RestoredDraft {
    message: String,
    text: String,
}

pub use crate::codex::history::ThreadRow;

#[derive(Debug)]
enum Pending {
    Options(String, routes_thread::Options),
    Limits(u64, u64, Option<crate::usage::reported::Reporter>),
    Discover(commands::Discovery),
    LeaveForTerminal(commands::Handoff),
    LeaveForMove(String),
    PrepareMoveWriter(moves::PrepareWriter),
    /// Best-effort release of a thread this client ended.
    Unsubscribe,
    Descendants(workers::Discovery),
    ChildIdentity(String),
    ThreadOp(thread_ops::PendingOp),
    PaletteSearch(u64),
    Mention(u64),
    Access {
        thread: String,
        follow_up: Option<Box<compose::Submit>>,
    },
    Compose(compose::Operation),
    Initialize,
    Account,
    RefreshAccount,
    List {
        generation: u64,
        cursor: Option<String>,
    },
    Read(String),
    Resume(String),
    History(String),
    NativeTail(String),
    NativeGuardianTail(String),
    NativeFullTail(String),
    ReadFullHistory(String),
    GuardianHistory(String),
    ResumeFullHistory(String),
}

impl Pending {
    fn loads_history_for(&self, id: &str) -> bool {
        match self {
            Self::Read(thread)
            | Self::Resume(thread)
            | Self::History(thread)
            | Self::NativeTail(thread)
            | Self::NativeGuardianTail(thread)
            | Self::NativeFullTail(thread)
            | Self::GuardianHistory(thread)
            | Self::ReadFullHistory(thread)
            | Self::ResumeFullHistory(thread) => thread == id,
            _ => false,
        }
    }
}

pub struct Store {
    host_opened: Option<String>,
    /// Codex items to inject before the next new thread's first turn.
    handoff_items: Option<Vec<serde_json::Value>>,
    /// Context windows the stock client reported, by model, not yet taken by the host.
    context_windows: Vec<(Option<String>, u64)>,
    /// The next new Claude session's first turn is a handoff block plus request.
    claude_handoff: bool,
    claude_move_session: Option<String>,
    host_annotations: HashMap<String, (Option<String>, serde_json::Value)>,
    commands_cache: std::sync::Mutex<Option<projection::CachedCommands>>,
    naming: Option<titles::Service>,
    authorized_models: HashMap<String, String>,
    next_options: Option<routes_thread::Options>,
    pub usage: crate::usage::Usage,
    archived_threads: HashSet<String>,
    commands: commands::Catalog,
    handoff_ready: Option<commands::Handoff>,
    /// The target of a handoff the host just confirmed, until a window takes it.
    continued: Option<(crate::host_protocol::Scope, String)>,
    moving_threads: HashSet<String>,
    pending_codex_moves: HashMap<String, moves::CodexRelease>,
    move_writer_releases: Vec<MoveWriterRelease>,
    move_writer_preparations: Vec<MoveWriterPreparation>,
    prepared_move_writers: HashMap<String, String>,
    unpublished_move_writers: HashSet<String>,
    unpublished_stamp: u64,
    moved_history: HashMap<String, moves::History>,
    terminal_threads: HashSet<String>,
    /// Threads whose live process this client ended. Cleared lazily: a thread
    /// that is live again is not reported as ended.
    ended_threads: HashSet<String>,
    /// Ended threads a message is waiting on: reopened, and the draft is sent once ready.
    resume_sends: HashSet<String>,
    promotions: HashMap<String, Promotion>,
    /// The host's stamp on the action being dispatched now. Each submit copies it, so a
    /// queued or deferred message keeps the sender that was current when it was accepted.
    sender: Option<crate::surface::Sender>,
    memory: Option<crate::memory::MemoryConfig>,
    memory_attachments: HashMap<String, crate::memory::Attachment>,
    memory_activity: HashMap<String, Vec<crate::memory::Activity>>,
    worker_notice_receipts: Vec<WorkerNoticeReceipt>,
    /// The stamp of each message waiting in `resume_sends`.
    resume_commands: HashMap<String, (crate::codex::request::ThreadCommand, bool)>,
    resume_senders: HashMap<String, crate::surface::Sender>,
    /// The Claude access mode an ended session had when its process went away, whether
    /// this client ended it or the host reaped the idle route. A send that reopens the
    /// session starts it in that mode; opening it from the list does not (see
    /// `claude_resume_send`).
    resume_access: HashMap<String, crate::runtime::Access>,
    /// An operator's explicit choice for the next reopen of an ended session.
    requested_resume_access: HashMap<String, crate::runtime::Access>,
    /// Operator-selected mode to apply when this live session becomes idle.
    queued_access: HashMap<String, crate::runtime::Access>,
    /// Subscription model chosen while browsing a saved Claude session.
    resume_models: HashMap<String, String>,
    /// OX reserved these new IDs and restored their unacknowledged input on failure.
    /// A deliberate retry can create the same ID if stock never wrote its journal.
    unsaved_claude_drafts: HashSet<String>,
    /// Text the host put back in a session's composer after a send it had acknowledged
    /// failed (identified by the last unsent message). Cleared by the next send.
    restored_drafts: HashMap<String, Vec<RestoredDraft>>,
    /// The launch contract of each hosted Claude worker session, kept with the session so
    /// every relaunch (cold resume, resume after a host restart, fork) starts under it.
    worker_contracts: HashMap<String, crate::claude_worker_contract::Contract>,
    /// The exact subscription model each pinned Claude worker session runs, kept like
    /// its contract so a continuation never falls back to the account default.
    worker_models: HashMap<String, String>,
    child_threads: HashMap<String, (String, PathBuf)>,
    /// The mode a new session starts in when nobody chose one: the saved
    /// "New sessions start in" setting, read when the session starts. `None`
    /// reads it from the saved preferences.
    start_mode: Option<fn(crate::runtime::Runtime) -> Option<crate::runtime::Access>>,
    /// The Desktop state directory holding the saved preferences. `None` uses
    /// the directory the process environment names.
    preferences: Option<PathBuf>,
    /// The file holding each harness's saved start model (`crate::start_models`),
    /// read when a new session starts. `None`, the default, saves nothing and starts
    /// new sessions as the stock client does: only the host points it at the Desktop
    /// state directory, so tests and other embedders never see a person's file.
    start_models: Option<PathBuf>,
    /// Set while the host launches a worker, handoff or routine. Those keep their own
    /// model rules and never take the saved start model meant for a person's drafts.
    automated_launch: bool,
    next_preset: Option<crate::codex::access::Access>,
    host_start: Option<crate::modes::Level>,
    review_yolo_resumes: bool,
    // False until the host publishes this resume's operator ask.
    held_yolo_resumes: HashMap<String, bool>,
    worker_ceilings: HashMap<String, crate::modes::Level>,
    selection: u64,
    pub prompt_queues: std::collections::BTreeMap<String, Vec<crate::mentions::QueuedPrompt>>,
    editing: Option<String>,
    preview_context: Option<usize>,
    show_stash: bool,
    stashes: HashMap<Option<String>, Vec<compose::Draft>>,
    drafts: HashMap<Option<String>, compose::Draft>,
    changed: Changed,
    profile: Profile,
    link: Link,
    pending: HashMap<i64, (Instant, Pending)>,
    seq: i64,
    state: Connection,
    catalog: catalog::Catalog,
    palette_search: palette_search::Search,
    mention: mention_menu::Search,
    front: bool,
    catalog_revision: u64,
    cursor: Option<String>,
    query: String,
    list_generation: u64,
    listing: bool,
    created_while_listing: HashSet<String>,
    notice: Option<String>,
    unknown: u64,
    asks: Vec<Ask>,
    transcripts: HashMap<String, Transcript>,
    selected: Option<String>,
    reopen: Vec<String>,
    /// A thread selected before the connection was ready; it opens as soon as it is.
    queued_open: Option<String>,
}

impl Store {
    /// Consume the verified identity returned by the last new/fork operation.
    /// Independent of UI selection and thread list notifications.
    pub fn take_opened(&mut self) -> Option<String> {
        self.host_opened.take()
    }
    /// Host-owned metadata published with a session row, such as a worker's
    /// origin stamp. `parent` nests the row under a session in another scope.
    pub fn annotate_session(
        &mut self,
        id: &str,
        parent: Option<String>,
        detail: serde_json::Value,
    ) {
        let next = (parent, detail);
        if self.host_annotations.get(id) != Some(&next) {
            self.host_annotations.insert(id.to_owned(), next);
            self.changed.mark(Changed::THREADS);
        }
    }
    /// The context windows the stock client reported since the last call, as
    /// (model, tokens): Claude Code's `result.modelUsage[].contextWindow` and
    /// Codex's `thread/tokenUsage/updated` `modelContextWindow`.
    pub fn take_context_windows(&mut self) -> Vec<(Option<String>, u64)> {
        std::mem::take(&mut self.context_windows)
    }
    pub fn opening_thread(&self) -> bool {
        // A replica waits for the host to report the session it asked for.
        if let Some(remote) = self.remote() {
            return remote.await_new.is_some();
        }
        self.antigravity_opening()
            || self.opencode_opening()
            || self.opening_claude_command()
            || self.pending.values().any(|(_, p)| {
                matches!(p, Pending::Compose(compose::Operation::New(_)))
                    || matches!(p,Pending::ThreadOp(op) if op.is_fork())
            })
    }

    pub fn open(profile: Profile, link: impl Into<Link>) -> io::Result<Self> {
        let mut store = Self::with_link(profile, link.into());
        store.request(Call::Initialize, Pending::Initialize)?;
        Ok(store)
    }
    fn with_link(profile: Profile, link: Link) -> Self {
        Self {
            host_opened: None,
            handoff_items: None,
            context_windows: Vec::new(),
            claude_handoff: false,
            claude_move_session: None,
            host_annotations: Default::default(),
            commands_cache: std::sync::Mutex::new(None),
            naming: None,
            authorized_models: Default::default(),
            next_options: None,
            usage: Default::default(),
            archived_threads: Default::default(),
            commands: Default::default(),
            handoff_ready: None,
            continued: None,
            moving_threads: HashSet::new(),
            pending_codex_moves: HashMap::new(),
            move_writer_releases: Vec::new(),
            move_writer_preparations: Vec::new(),
            prepared_move_writers: HashMap::new(),
            unpublished_move_writers: HashSet::new(),
            unpublished_stamp: catalog::fresh_stamp(),
            moved_history: HashMap::new(),
            terminal_threads: Default::default(),
            ended_threads: Default::default(),
            resume_sends: Default::default(),
            promotions: Default::default(),
            sender: None,
            memory: None,
            memory_attachments: HashMap::new(),
            memory_activity: HashMap::new(),
            worker_notice_receipts: Vec::new(),
            resume_commands: Default::default(),
            resume_senders: Default::default(),
            resume_access: Default::default(),
            requested_resume_access: Default::default(),
            queued_access: Default::default(),
            resume_models: Default::default(),
            unsaved_claude_drafts: Default::default(),
            restored_drafts: Default::default(),
            worker_contracts: Default::default(),
            worker_models: Default::default(),
            child_threads: Default::default(),
            next_preset: None,
            host_start: None,
            review_yolo_resumes: false,
            held_yolo_resumes: HashMap::new(),
            worker_ceilings: HashMap::new(),
            start_mode: None,
            preferences: None,
            start_models: None,
            automated_launch: false,
            selection: 0,
            prompt_queues: Default::default(),
            editing: None,
            preview_context: None,
            show_stash: false,
            stashes: Default::default(),
            drafts: HashMap::new(),
            changed: Changed::default(),
            profile,
            link,
            pending: HashMap::new(),
            seq: 0,
            state: Connection::Connecting,
            catalog: Default::default(),
            palette_search: Default::default(),
            mention: Default::default(),
            front: true,
            catalog_revision: 0,
            cursor: None,
            query: String::new(),
            list_generation: 0,
            listing: false,
            created_while_listing: HashSet::new(),
            notice: None,
            unknown: 0,
            asks: Vec::new(),
            transcripts: HashMap::new(),
            selected: None,
            reopen: vec![],
            queued_open: None,
        }
    }

    pub fn read_limits(&mut self) -> io::Result<()> {
        if self.remote().is_some() {
            if self.state != Connection::Ready
                || self.profile.route != Route::CODEX_SUBSCRIPTION
                || self.usage.loading
            {
                return Ok(());
            }
            self.forward(crate::actions::Action::ReadAccountLimits)?;
            self.usage.requested = true;
            self.usage.loading = true;
            return Ok(());
        }
        if self.state != Connection::Ready
            || self.profile.route != Route::CODEX_SUBSCRIPTION
            || self.usage.loading
        {
            return Ok(());
        }
        self.request(
            Call::Limits,
            Pending::Limits(
                self.usage.version(),
                crate::usage::reported::next_sequence(),
                self.usage.reporter,
            ),
        )?;
        self.usage.requested = true;
        self.usage.loading = true;
        Ok(())
    }
    /// Revalidate thread identity and billing before restoring a subscription.
    /// Returns `true` when the replica resumed from its previous cursor in place.
    pub fn recover_from(&mut self, previous: &mut Self) -> bool {
        if self.is_host_client() && previous.is_host_client() {
            if self.resume_replica(previous) {
                return true;
            }
            if self.profile.project == previous.profile.project
                && self.profile.route == previous.profile.route
            {
                self.selected.clone_from(&previous.selected);
                self.front = previous.front;
                self.query.clone_from(&previous.query);
                self.recover_replica(previous);
            }
            return false;
        }
        if self.profile != previous.profile {
            return false;
        }
        if self.is_opencode() {
            self.stashes = std::mem::take(&mut previous.stashes);
            self.drafts = std::mem::take(&mut previous.drafts);
            self.selected.clone_from(&previous.selected);
            return false;
        }
        self.child_threads = std::mem::take(&mut previous.child_threads);
        self.terminal_threads = std::mem::take(&mut previous.terminal_threads);
        self.moving_threads = std::mem::take(&mut previous.moving_threads);
        self.unpublished_move_writers = std::mem::take(&mut previous.unpublished_move_writers);
        self.unpublished_stamp = catalog::fresh_stamp();
        self.moved_history = std::mem::take(&mut previous.moved_history);
        self.ended_threads = previous.ended_threads.clone();
        self.resume_access = std::mem::take(&mut previous.resume_access);
        self.requested_resume_access = std::mem::take(&mut previous.requested_resume_access);
        self.resume_models = std::mem::take(&mut previous.resume_models);
        self.unsaved_claude_drafts = std::mem::take(&mut previous.unsaved_claude_drafts);
        self.restored_drafts = std::mem::take(&mut previous.restored_drafts);
        self.worker_contracts = std::mem::take(&mut previous.worker_contracts);
        self.worker_models = std::mem::take(&mut previous.worker_models);
        self.worker_ceilings = std::mem::take(&mut previous.worker_ceilings);
        self.authorized_models = std::mem::take(&mut previous.authorized_models);
        self.next_options = previous.next_options.take();
        self.selected = previous.selected.clone();
        self.selection = previous.selection;
        self.reopen = previous
            .transcripts
            .iter()
            .filter(|(id, t)| {
                // The selected thread always loads its history, ended or not; an
                // ended thread that is merely open elsewhere stays closed.
                self.selected.as_ref() == Some(*id)
                    || (!previous.ended_threads.contains(*id)
                        && (t.active_turn().is_some() || t.is_loading()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        self.reopen.extend(std::mem::take(&mut previous.reopen));
        self.reopen.retain(|id| !self.moving_threads.contains(id));
        self.reopen.sort_unstable();
        self.reopen.dedup();
        self.stashes = std::mem::take(&mut previous.stashes);
        self.drafts = std::mem::take(&mut previous.drafts);
        self.next_preset = previous.next_preset;
        self.catalog = std::mem::take(&mut previous.catalog);
        self.front = previous.front;
        self.catalog_revision = previous.catalog_revision + 1;
        self.query = previous.query.clone();
        if self.is_antigravity() {
            self.antigravity_reopen();
        }
        if self.is_session_scoped() && self.state == Connection::Ready {
            self.reopen_claude_history();
        }
        false
    }

    pub fn runtime_name(&self) -> &'static str {
        self.profile.route.runtime.name()
    }
    pub fn profile(&self) -> &Profile {
        &self.profile
    }
    pub fn state(&self) -> &Connection {
        &self.state
    }
    pub fn archived_threads(&self) -> &HashSet<String> {
        &self.archived_threads
    }
    pub fn catalog_revision(&self) -> u64 {
        self.catalog_revision
    }
    pub fn threads(&self) -> &[ThreadRow] {
        &self.catalog.rows
    }
    /// Show `text` as the scope's notice, for host flows that warn the operator.
    pub fn refresh_checkpoint_row(&mut self, id: &str) {
        self.changed.mark(Changed::THREADS);
        self.changed.transcript(id);
    }
    pub fn post_notice(&mut self, text: impl Into<String>) {
        self.notice = Some(text.into());
        self.changed.mark(Changed::NOTICE);
    }
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }
    pub fn asks(&self) -> &[Ask] {
        &self.asks
    }
    /// Whether this scope currently holds live work, pending requests, or
    /// unsent local drafts that should keep its desktop pane pinned rather
    /// than hibernated in the background.
    pub fn has_pinned_activity(&self) -> bool {
        !self.asks.is_empty()
            || self.opening_thread()
            || !self.pending.is_empty()
            || self.remote().is_some_and(replica::Remote::has_pending)
            || self.queued_open.is_some()
            || !self.moving_threads.is_empty()
            || !self.resume_sends.is_empty()
            || !self.restored_drafts.is_empty()
            || self
                .drafts
                .values()
                .any(compose::Draft::has_unsent_or_pending)
            || self.transcripts.values().any(|t| t.active_turn().is_some())
            || self.catalog.rows.iter().any(|row| {
                row.status
                    .as_ref()
                    .and_then(|status| status.label())
                    .is_some_and(|label| matches!(label, "Running" | "Needs you"))
            })
    }
    /// What an ask would do, beyond its own detail: the diff of the file changes
    /// it applies, or the command of the item it names when the detail lacks it.
    /// The item comes from the thread's transcript; a replica that was not sent the
    /// thread's items uses the file changes the host sent with the ask.
    pub fn ask_preview(&self, ask: &Ask) -> Option<String> {
        let join = |changes: &mut dyn Iterator<Item = (&str, &str)>| {
            changes
                .map(|(path, diff)| format!("{path}\n{diff}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        if let (Some(thread), Some(turn), Some(item)) = (&ask.thread, &ask.turn, &ask.item)
            && let Some(entry) = self.transcript(thread).and_then(|t| {
                t.entry(&crate::transcript::ItemKey {
                    turn: turn.clone(),
                    item: item.clone(),
                })
            })
        {
            return match &entry.item {
                crate::transcript::item::Item::FileChange { changes, .. } => Some(join(
                    &mut changes.iter().map(|c| (c.path.as_str(), &*c.diff)),
                )),
                crate::transcript::item::Item::CommandExecution { command, .. }
                    if !ask.detail.contains(command.as_str()) =>
                {
                    Some(command.clone())
                }
                _ => None,
            };
        }
        let changes = self.remote()?.ask_changes.get(&ask.id)?;
        Some(join(
            &mut changes.iter().map(|c| (c.path.as_str(), c.diff.as_str())),
        ))
    }
    pub fn answer(&mut self, id: &RequestId, index: usize) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::AnswerAsk(id.clone(), index));
        }
        if self.is_opencode() {
            return self.opencode_dispatch(crate::actions::Action::AnswerAsk(id.clone(), index));
        }
        let pos =
            self.asks.iter().position(|a| &a.id == id).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "Request already resolved")
            })?;
        let answer = self.asks[pos]
            .decisions()
            .get(index)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Decision unavailable"))?;
        if self.asks[pos].reply_as_message {
            // The optional form has a single Dismiss action and no RPC to resolve.
            self.asks.remove(pos);
            self.changed.mark(Changed::ASK);
            return Ok(());
        }
        let answer = answer.answer.clone();
        if self.is_antigravity() {
            self.antigravity_answer(id, answer.0)?
        } else if matches!(self.link, Link::Claude(_)) {
            self.claude_response(id, answer.0)?
        } else {
            self.link.codex()?.answer(id.clone(), answer)?
        }
        self.asks.remove(pos);
        self.changed.mark(Changed::ASK);
        Ok(())
    }
    pub fn answer_questions(&mut self, id: &RequestId, values: &[String]) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::AnswerQuestions(
                id.clone(),
                values.to_vec(),
            ));
        }
        let pos = self
            .asks
            .iter()
            .position(|ask| &ask.id == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Request already resolved"))?;
        if self.is_opencode() {
            let ask = &self.asks[pos];
            if ask.questions.is_empty() || ask.questions.len() != values.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Choose an answer for every question",
                ));
            }
            let structured = values
                .iter()
                .zip(&ask.questions)
                .map(|(value, question)| crate::asks::structured_answer(value, question))
                .collect();
            return self.opencode_dispatch(crate::actions::Action::AnswerOpenCodeQuestions(
                id.clone(),
                structured,
            ));
        }
        if self.asks[pos].reply_as_message {
            return self.reply_to_async_question(pos, values);
        }
        if matches!(self.link, Link::Claude(_)) {
            self.claude_questions(id, values)?
        } else {
            let answer = self.asks[pos].form_answer(values)?;
            self.link.codex()?.answer(id.clone(), answer)?
        }
        self.asks.remove(pos);
        self.changed.mark(Changed::ASK);
        Ok(())
    }
    pub fn unknown_frames(&self) -> u64 {
        self.unknown
    }
    pub fn has_more(&self) -> bool {
        self.cursor.is_some() && !self.listing
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.remote().is_some() {
            return None;
        }
        self.pending
            .values()
            .map(|(when, _)| *when)
            .chain(self.native_deadline())
            .chain(self.antigravity_deadline())
            .min()
    }

    fn request(&mut self, call: Call, pending: Pending) -> io::Result<()> {
        self.seq += 1;
        if let Err(err) = self.link.codex()?.request(self.seq, call) {
            self.failed(pending, err.to_string());
            return Err(err);
        }
        self.pending.insert(
            self.seq,
            (Instant::now() + Duration::from_secs(90), pending),
        );
        Ok(())
    }

    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn search(&mut self, query: String) -> io::Result<()> {
        if self.remote().is_some() {
            if self.query == query {
                return Ok(());
            }
            self.query = query.clone();
            self.remote_mut().restore = None;
            return self.forward(crate::actions::Action::SearchThreads(query));
        }
        if self.query == query {
            return Ok(());
        }
        self.query = query;
        self.list_generation += 1;
        self.cursor = None;
        self.listing = false;
        self.catalog.clear();
        self.catalog_revision += 1;
        self.changed.mark(Changed::THREADS);
        self.list_more()
    }
    fn stale_page(&self, pending: &Pending) -> bool {
        matches!(pending,Pending::List{generation,..} if *generation!=self.list_generation)
            || matches!(pending, Pending::PaletteSearch(generation) if *generation != self.palette_search.generation)
    }
    pub fn list_more(&mut self) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::MoreThreads);
        }
        if self.is_antigravity() {
            return self.antigravity_list();
        }
        if matches!(self.link, Link::Claude(_)) {
            self.claude_list();
            return Ok(());
        }
        if self.listing || !matches!(self.state, Connection::Ready | Connection::SignInRequired) {
            return Ok(());
        }
        self.request(
            Call::List {
                project: self.profile.project.clone(),
                query: self.query.clone(),
                cursor: self.cursor.clone(),
            },
            Pending::List {
                generation: self.list_generation,
                cursor: self.cursor.clone(),
            },
        )?;
        self.listing = true;
        Ok(())
    }

    pub fn tick(&mut self, now: Instant) {
        if self.remote().is_some() {
            return;
        }
        if self.is_antigravity() {
            self.antigravity_tick(now);
            return;
        }
        self.refresh_native(now, false);
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, (when, _))| *when <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some((_, pending)) = self.pending.remove(&id) {
                self.link.forget(id);
                self.forget_delivery(&pending);
                self.failed(pending, "Codex request timed out".into());
            }
        }
    }

    fn failed(&mut self, pending: Pending, message: String) {
        if self.stale_page(&pending) {
            return;
        }
        self.signal_reply(&pending);
        match pending {
            Pending::Options(id, _) => {
                let expected = self.expected_alias(&id).map(str::to_owned);
                let transcript = self.transcripts.entry(id).or_default();
                if expected.is_some() && expected != transcript.model {
                    transcript.ready = false;
                    transcript.verified = false;
                }
                transcript.error = Some(message);
            }
            Pending::Limits(..) => {
                self.usage.loading = false;
                self.usage.error = Some(message);
            }
            Pending::Mention(version) => {
                if version == self.mention.version {
                    self.mention.error = Some(message);
                }
            }
            Pending::PaletteSearch(_) => self.palette_search.failed(message),
            Pending::ThreadOp(_) => self.notice = Some(message),
            Pending::ChildIdentity(_) => (), // A child can exit before its metadata arrives.
            Pending::Descendants(_) => {
                self.notice = Some(message);
            }
            Pending::LeaveForTerminal(handoff) => {
                if let Some(id) = handoff.thread {
                    self.terminal_threads.remove(&id);
                }
                self.notice = Some(message);
            }
            Pending::LeaveForMove(id) => self.complete_move_writer_release(&id, Err(message)),
            Pending::PrepareMoveWriter(operation) => {
                self.finish_move_writer_preparation(operation.id(), Err(message));
            }
            Pending::Unsubscribe => (),
            Pending::Discover(stage) => self.discovery_failed(stage, message),
            Pending::Compose(op) => self.compose_failed(op, message),
            Pending::RefreshAccount => (),
            Pending::Initialize | Pending::Account => self.state = Connection::Closed(message),
            Pending::Access { thread, follow_up } => {
                if let Some(announced) = self.held_yolo_resumes.get_mut(&thread) {
                    *announced = false;
                }
                if let Some(submit) = follow_up {
                    self.compose_failed(compose::Operation::Send(*submit), message);
                } else {
                    self.transcripts.entry(thread).or_default().error = Some(message);
                }
            }
            Pending::Resume(id) | Pending::ResumeFullHistory(id)
                if message.contains(Self::WRITER_LOCK) =>
            {
                self.native_locked(id)
            }
            Pending::Read(id)
            | Pending::Resume(id)
            | Pending::History(id)
            | Pending::NativeTail(id)
            | Pending::NativeGuardianTail(id)
            | Pending::NativeFullTail(id)
            | Pending::GuardianHistory(id)
            | Pending::ReadFullHistory(id)
            | Pending::ResumeFullHistory(id) => {
                self.held_yolo_resumes.remove(&id);
                let transcript = self.transcripts.entry(id).or_default();
                transcript.loading = false;
                transcript.before_resume.clear();
                transcript.error = Some(message);
            }
            Pending::List { .. } => {
                self.listing = false;
                self.notice = Some(message);
            }
        }
    }

    fn signal_reply(&mut self, pending: &Pending) {
        match pending {
            Pending::Mention(_)
            | Pending::LeaveForTerminal(_)
            | Pending::Discover(_)
            | Pending::Limits(..) => self.changed.mark(Changed::NOTICE),
            Pending::Compose(op) => {
                self.changed.mark(Changed::THREADS);
                if let Some(id) = op.thread() {
                    self.changed.transcript(id);
                }
            }
            Pending::ThreadOp(_) => self.changed.mark(Changed::THREADS),
            Pending::Unsubscribe | Pending::PrepareMoveWriter(_) => (),
            Pending::Initialize | Pending::Account | Pending::RefreshAccount => {
                self.changed.mark(Changed::CONNECTION)
            }
            Pending::PaletteSearch(_)
            | Pending::ChildIdentity(_)
            | Pending::List { .. }
            | Pending::Descendants(_) => self.changed.mark(Changed::THREADS),
            Pending::Options(id, _)
            | Pending::LeaveForMove(id)
            | Pending::Access { thread: id, .. }
            | Pending::Read(id)
            | Pending::Resume(id)
            | Pending::History(id)
            | Pending::NativeTail(id)
            | Pending::NativeGuardianTail(id)
            | Pending::NativeFullTail(id)
            | Pending::GuardianHistory(id)
            | Pending::ReadFullHistory(id)
            | Pending::ResumeFullHistory(id) => self.changed.transcript(id),
        }
    }

    pub fn drain(&mut self, batch: Vec<LinkEvent>, now: Instant) -> Changed {
        for event in batch {
            self.apply(event);
        }
        self.tick(now);
        self.flush_access_changes();
        self.flush_resume_sends();
        std::mem::take(&mut self.changed)
    }

    pub fn apply(&mut self, event: LinkEvent) {
        self.apply_checking_follow_up(event, |_| true);
    }

    /// A hosted subscription steer can become a new turn after its account check.
    /// Check the host's current move reservation before sending that follow-up.
    pub fn apply_checking_follow_up(
        &mut self,
        event: LinkEvent,
        can_start_turn: impl FnOnce(&str) -> bool,
    ) {
        if let Err(err) = self.handle(event, can_start_turn) {
            self.changed.mark(Changed::NOTICE);
            self.notice = Some(err.to_string());
        }
        self.flush_access_changes();
    }

    fn handle(
        &mut self,
        event: LinkEvent,
        can_start_turn: impl FnOnce(&str) -> bool,
    ) -> io::Result<()> {
        let frame = match event {
            LinkEvent::Host(frame) => return self.apply_host(*frame),
            LinkEvent::Frame(frame) => frame,
            LinkEvent::Title { key, name } => {
                self.generated_title(key, name);
                return Ok(());
            }
            LinkEvent::Antigravity(event) => return self.antigravity_event(event),
            LinkEvent::Claude(update) => return self.claude_event(update),
            LinkEvent::OpenCode(event) => return self.opencode_event(event),
            LinkEvent::SignInRequired => {
                self.state = Connection::SignInRequired;
                self.changed.mark(Changed::CONNECTION);
                return Ok(());
            }
            LinkEvent::Closed {
                reason,
                stderr_tail,
            } => {
                let reason = crate::links::close_reason(&reason, &stderr_tail);
                let keeping = self.keep_for_resume();
                let sign_in = self.state == Connection::SignInRequired;
                self.changed.mark(Changed::CONNECTION | Changed::ASK);
                for (_, (_, pending)) in std::mem::take(&mut self.pending) {
                    self.forget_delivery(&pending);
                    self.failed(pending, reason.clone());
                }
                for id in std::mem::take(&mut self.pending_codex_moves).into_keys() {
                    self.complete_move_writer_release(&id, Err(reason.clone()));
                }
                self.state = if sign_in {
                    Connection::SignInRequired
                } else {
                    Connection::Closed(reason.clone())
                };
                self.asks.clear();
                self.listing = false;
                self.resume_sends.clear();
                self.resume_senders.clear();
                self.resume_commands.clear();
                self.held_yolo_resumes.clear();
                self.clear_sent_drafts();
                for row in &mut self.catalog.rows {
                    row.status = None;
                }
                let mut kept = vec![];
                for (id, thread) in &mut self.transcripts {
                    thread.clear_output_rate();
                    let active_turn = thread.active_turn.take();
                    let was_busy = active_turn.is_some() || thread.is_loading();
                    if self.selected.as_ref() == Some(id)
                        || (was_busy && !self.ended_threads.contains(id))
                    {
                        self.reopen.push(id.clone());
                    }
                    let thread = replica::KeptThread {
                        active_turn,
                        verified: std::mem::take(&mut thread.verified),
                        ready: std::mem::take(&mut thread.ready),
                        loading: std::mem::take(&mut thread.loading),
                        access: thread.access.take(),
                        ceiling: thread.ceiling.take(),
                    };
                    if keeping {
                        kept.push((id.clone(), thread));
                    }
                }
                for (id, thread) in kept {
                    self.keep_thread(id, thread);
                }
                return Ok(());
            }
        };
        match frame {
            Frame::Reply {
                id: RequestId::Number(id),
                result,
            } => {
                let Some((_, pending)) = self.pending.remove(&id) else {
                    return Ok(());
                };
                if self.stale_page(&pending) {
                    return Ok(());
                }
                self.signal_reply(&pending);
                let value = match result {
                    Ok(v) => v,
                    Err(err) => {
                        if err.invalid_reply {
                            self.forget_delivery(&pending);
                        }
                        self.rpc_failed(pending, err);
                        return Ok(());
                    }
                };
                if self.profile.route == Route::CODEX_SUBSCRIPTION
                    && let Reply::Account(account) = &value
                {
                    self.usage.codex_account(account);
                }
                match (pending, value) {
                    (Pending::LeaveForTerminal(handoff), Reply::Unsubscribed(_)) => {
                        self.handoff_ready = Some(handoff);
                    }
                    (Pending::LeaveForMove(id), Reply::Unsubscribed(reply)) => {
                        self.acknowledge_codex_move_release(&id, reply.status);
                    }
                    (Pending::PrepareMoveWriter(operation), reply) => {
                        self.apply_move_writer_reply(operation, reply);
                    }
                    (Pending::Unsubscribe, _) => (),
                    (Pending::ThreadOp(op), reply) => self.finish_thread_op(op, reply)?,
                    (Pending::ChildIdentity(id), Reply::Read(read, _)) => {
                        self.observe_child_identity(&id, *read.thread);
                    }
                    (Pending::Descendants(discovery), Reply::Threads(page)) => {
                        self.discovered(discovery, page)?
                    }
                    (Pending::Discover(stage), reply) => self.discovery_reply(stage, reply)?,
                    (
                        Pending::Access {
                            thread,
                            follow_up: Some(submit),
                        },
                        Reply::Acknowledged,
                    ) => {
                        if can_start_turn(&thread) {
                            self.transmit(*submit)?;
                        } else {
                            self.compose_failed(
                                compose::Operation::Send(*submit),
                                "The next turn is reserved for the host move.".into(),
                            );
                        }
                    }
                    (Pending::Access { .. }, Reply::Acknowledged) => (),
                    (Pending::Options(id, options), Reply::Acknowledged) => {
                        self.apply_options(&id, options)
                    }
                    (Pending::Compose(op), reply) => {
                        self.compose_reply(op, reply, can_start_turn)?
                    }
                    (Pending::Initialize, Reply::Acknowledged) => {
                        self.link.codex()?.initialized()?;
                        if self.profile.route == Route::CODEX_SUBSCRIPTION {
                            self.request(Call::Account, Pending::Account)?;
                        } else {
                            self.connected()?;
                        }
                    }
                    (Pending::Limits(version, started, account), Reply::Limits(limits)) => {
                        self.usage.loading = false;
                        if account == self.usage.reporter {
                            self.usage.read(*limits, version, started)
                        }
                    }
                    (Pending::Account | Pending::RefreshAccount, Reply::Account(account))
                        if !account.chatgpt() =>
                    {
                        self.state = Connection::SignInRequired;
                        self.list_more()?;
                    }
                    (Pending::Account, Reply::Account(_)) => self.connected()?,
                    (Pending::RefreshAccount, Reply::Account(_)) => (),
                    (Pending::Read(id), Reply::Read(read, _)) => self.checked_read(&id, read),
                    (Pending::Resume(id), Reply::Resume(reply, _)) => {
                        self.checked_resume(&id, *reply)
                    }
                    (Pending::ResumeFullHistory(id), Reply::Resume(mut reply, Some(page))) => {
                        reply.initial_turns_page = Some(page);
                        self.checked_resume(&id, *reply);
                    }
                    (Pending::ReadFullHistory(id), Reply::Read(read, Some(page))) => {
                        self.full_history_read(id, read, page);
                    }
                    (pending @ Pending::ReadFullHistory(_), Reply::Read(_, None))
                    | (pending @ Pending::NativeFullTail(_), Reply::Read(_, None))
                    | (pending @ Pending::ResumeFullHistory(_), Reply::Resume(_, None)) => {
                        self.failed(
                            pending,
                            "Codex did not return the requested thread history".into(),
                        );
                    }
                    (Pending::History(id), Reply::Turns(page)) => {
                        self.stock_history_page(&id, page)?
                    }
                    (Pending::NativeTail(id), Reply::Turns(page)) => {
                        self.native_tail_page(&id, page)?
                    }
                    (Pending::NativeFullTail(id), Reply::Read(read, Some(page))) => {
                        self.native_full_tail_read(id, read, page);
                    }
                    (Pending::NativeGuardianTail(id), Reply::Read(read, Some(page)))
                        if read.guardian =>
                    {
                        if let Err(error) = self.verify_identity(&id, &read.thread) {
                            self.failed(Pending::NativeGuardianTail(id), error.to_string());
                        } else {
                            self.apply_native_tail(&id, page);
                        }
                    }
                    (Pending::GuardianHistory(id), Reply::Read(read, Some(page)))
                        if read.guardian =>
                    {
                        if let Err(error) = self.verify_identity(&id, &read.thread) {
                            self.failed(Pending::History(id), error.to_string());
                        } else {
                            self.history_page(&id, page);
                        }
                    }
                    (Pending::Mention(version), Reply::Files(files)) => {
                        if version == self.mention.version {
                            self.mention.paths = files
                                .files
                                .into_iter()
                                .filter_map(|f| {
                                    f.in_project(&self.profile.project)
                                        .map(std::path::Path::to_owned)
                                })
                                .collect();
                        }
                    }
                    (Pending::PaletteSearch(_), Reply::Threads(page)) => {
                        self.palette_search.add(&self.profile.project, page)
                    }
                    (Pending::List { cursor, .. }, Reply::Threads(page)) => {
                        self.listing = false;
                        self.catalog_revision += 1;
                        if cursor.is_none() {
                            // Rows the listing returned stay, and so do the workers of those
                            // parents (they live in subdirectories the page loop skips).
                            let mut retained = self.created_while_listing.clone();
                            // A thread the host knows but discovery has not listed yet
                            // (a fresh one, or one reaped before it was indexed) stays
                            // resumable by a send.
                            retained.extend(self.ended_threads.iter().cloned());
                            retained.extend(self.resume_sends.iter().cloned());
                            retained.extend(
                                page.data
                                    .iter()
                                    .filter(|row| row.cwd == self.profile.project)
                                    .map(|row| row.id.clone()),
                            );
                            self.catalog.keep(&retained);
                        }
                        self.created_while_listing.clear();
                        for row in page.data {
                            if row.cwd == self.profile.project {
                                if self.catalog.get(&row.id).is_some() {
                                    self.sync_title(&row);
                                } else {
                                    self.record_lineage(&row);
                                    self.catalog.insert(row);
                                }
                            }
                        }
                        if cursor.is_some() && cursor == page.next_cursor {
                            self.cursor = None;
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Codex repeated a thread list cursor",
                            ));
                        }
                        self.cursor = page.next_cursor;
                    }
                    (pending, _) => self.failed(pending, "Unexpected Codex response type".into()),
                }
            }
            Frame::Activity(mut activity) => {
                self.observe_async_questions(&mut activity);
                if matches!(
                    activity.change,
                    crate::codex::activity::Change::TurnCompleted { error: None, .. }
                ) {
                    self.title_after_turn(&activity.thread);
                }

                if let crate::codex::activity::Change::Item { row, .. } = &activity.change
                    && let crate::transcript::item::Item::AgentOperation {
                        tool,
                        sender_thread_id,
                        receiver_thread_ids,
                        ..
                    } = &row.item
                    && tool == "spawnAgent"
                    && sender_thread_id == &activity.thread
                    && receiver_thread_ids
                        .iter()
                        .any(|id| !self.child_threads.contains_key(id))
                {
                    for id in receiver_thread_ids {
                        self.read_missing_child(id)?;
                    }
                    self.discover_children(&activity.thread)?;
                }
                self.catalog_activity(&activity);
                if let Some(t) = self.transcripts.get_mut(&activity.thread) {
                    if t.verified && t.ready {
                        let active = t.active_turn.is_some();
                        let content_only = matches!(
                            activity.change,
                            crate::codex::activity::Change::Delta { .. }
                                | crate::codex::activity::Change::Item { .. }
                        );
                        let completed = matches!(
                            activity.change,
                            crate::codex::activity::Change::TurnCompleted { .. }
                        );
                        let unread = (!self.front
                            || self.selected.as_deref() != Some(activity.thread.as_str()))
                            && !t.unread;
                        t.unread |= unread;
                        if content_only {
                            self.changed.transcript_content(&activity.thread);
                        } else {
                            self.changed.transcript(&activity.thread);
                        }
                        t.apply_live_activity(activity);
                        if active != t.active_turn.is_some() || unread || completed {
                            self.changed.mark(Changed::THREADS);
                        }
                    } else if t.loading {
                        t.before_resume.push(activity);
                    }
                }
            }
            Frame::InvalidNotice { method, reason } => {
                self.changed.mark(Changed::NOTICE);
                self.unknown += 1;
                self.notice = Some(format!("Could not read {}: {reason}", method.as_str()));
            }
            Frame::Unknown { id, .. } => {
                self.unknown += 1;
                if let Some(id) = id {
                    self.link
                        .codex()?
                        .reject(id, -32601, "Unsupported request")?;
                }
            }
            Frame::Ask(ask) => {
                if ask.decisions().is_empty() && ask.questions.is_empty() {
                    self.link.codex()?.reject(
                        ask.id,
                        -32601,
                        "This desktop cannot render the requested form",
                    )?;
                } else if !self.asks.iter().any(|a| a.id == ask.id) {
                    self.changed.mark(Changed::ASK);
                    // A server request pauses the tool. Keep it ahead of optional
                    // questions when a client shows one request at a time.
                    let index = self.asks.partition_point(|ask| !ask.reply_as_message);
                    self.asks.insert(index, ask);
                }
            }
            Frame::Notice(notice) => self.notification(notice)?,
            Frame::Reply { .. } => (),
        }
        Ok(())
    }
    fn connected(&mut self) -> io::Result<()> {
        self.state = Connection::Ready;
        self.list_more()?;
        let reopened = std::mem::take(&mut self.reopen);
        for id in &reopened {
            if self.in_terminal(id) {
                continue;
            }
            self.request(Call::Read(id.clone()), Pending::Read(id.clone()))?;
            self.mark_loading(id);
        }
        if let Some(id) = self.queued_open.take()
            && self.selected.as_deref() == Some(id.as_str())
            && !reopened.contains(&id)
            && !self.in_terminal(&id)
        {
            if let Some(t) = self.transcripts.get_mut(&id) {
                t.loading = false;
            }
            self.open_catalog_id(&id)?;
        }
        Ok(())
    }
}

mod history;

mod async_questions;
mod compose;
use compose::Promotion;
pub use compose::PromotionResult;
pub use compose::WorkerNoticeReceipt;

mod notifications;

mod catalog;

mod commands;
mod mention_menu;
mod palette_search;

mod workers;

mod thread_ops;
pub(crate) use thread_ops::ThreadOperation;

pub mod routes_thread;
