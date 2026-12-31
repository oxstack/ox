//! The public host decides a request's destination before sending it. A client
//! can reconnect to a different socket while a generation is draining.
use ox_desk_core::{actions::Action, host_protocol::Scope, runtime::RequestId};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Slot {
    Primary,
    Secondary,
}

pub enum Target<'a> {
    Conversation(&'a str),
    Approval(&'a RequestId),
    Draft,
    /// Shown in the scope detail of the engine where new conversations start.
    Scope,
    /// A session move, held by the engine whose move ledger lists it.
    Move(&'a str),
    /// Only the host itself sends it.
    Host,
}

pub fn target(action: &Action) -> Target<'_> {
    use Action::*;
    match action {
        OpenCatalogRow(row) | ConfirmAliasAndResume(row) => Target::Conversation(&row.id),
        QueuePrompt(id, _)
        | EditQueuedPrompt(id, ..)
        | ReorderQueuedPrompt(id, ..)
        | PromoteQueuedPrompt(id, _)
        | RemoveQueuedPrompt(id, _)
        | SelectThread(id)
        | GenerateTitle(id)
        | ArchiveThread(id)
        | ForkThread(id)
        | LoadOlder(id)
        | ReadItems(id, _)
        | Stop(id)
        | EndSession(id)
        | ForceEndSession(id)
        | SetAccess(id, _)
        | ResumeHere(id)
        | RenameThread(id, _)
        | YoloGrant(id, _)
        | LinkedShellGrant(id, _)
        | WatchPr(id, _)
        | StopWatchingPr(id, _)
        | InvestigatePr(id)
        | ArmQuotaResume(id, _)
        | CancelQuotaResume(id)
        | CompactThread(id)
        | DismissError(id) => Target::Conversation(id),
        StartWorker(s) => Target::Conversation(&s.parent),
        StartHandoff(s) => Target::Conversation(&s.source),
        MoveSession(s) => Target::Conversation(&s.thread),
        PreflightPortableTask(req) => Target::Conversation(&req.thread),
        BuildExecutionPlan(req) => req
            .thread
            .as_deref()
            .map_or(Target::Draft, Target::Conversation),
        AnswerAsk(id, _) | AnswerQuestions(id, _) | AnswerOpenCodeQuestions(id, _) => {
            Target::Approval(id)
        }
        Fleet(id, _)
        | Evidence(id)
        | GenerateReviewGuide(id, _)
        | CancelReviewGuide(id)
        | AskSideChat(id, _)
        | CancelSideChat(id)
        | CloseSideChat(id)
        | ClearSideChat(id)
        | Checkpoint(id, ..) => Target::Conversation(id),
        SendImages(id, ..)
        | SendText(id, _)
        | Submit(id)
        | DraftEdit(id, _)
        | Mention(id, _)
        | ModelOptions(id, _)
        | ExecuteCommand(id)
        | NativeCommand(id, _)
        | PaletteCommand(id, _)
        | Terminal(id)
        | TerminalText(id, _)
        | ReadGitDiff(id, _)
        | ManageMemoryLifecycle(id, _) => id.as_deref().map_or(Target::Draft, Target::Conversation),
        NewDraft | SetNextAccess(_) => Target::Draft,
        PaletteSearch(_) | PaletteMore | SearchThreads(_) | MoreThreads | DismissNotice
        | ReadAccountLimits => Target::Scope,
        CancelMove(operation) | CheckMove(operation) | RetryMove(operation) => {
            Target::Move(operation)
        }
        InjectHandoff(..) => Target::Host,
    }
}

/// Shared advisory occupancy lock for one active `(project, slot)` scope.
/// Explicitly unlocks on drop so a child forked concurrently on another thread
/// cannot keep the open file description's lock alive between `fork` and `exec`.
pub(crate) struct ProjectOccupancy(File);

impl Drop for ProjectOccupancy {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub struct Ownership {
    directory: PathBuf,
    selection: PathBuf,
}

impl Ownership {
    pub fn open(state: &Path) -> io::Result<Self> {
        let directory = state.join("session-owners-v1");
        ox_host_service::private_directory(&directory)?;
        Ok(Self {
            directory,
            selection: state.join(super::absorb::SELECTION),
        })
    }

    // A scoped subscription cannot see the peer's other routes. Share one
    // advisory lock per project and engine, released on drop or process exit.
    fn occupancy(&self, project: &Path, slot: Slot) -> io::Result<File> {
        let path = self.path(&("active-project", project, slot))?;
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    }
    pub(crate) fn occupy(&self, project: &Path, slot: Slot) -> io::Result<ProjectOccupancy> {
        let file = self.occupancy(project, slot)?;
        file.lock_shared()?;
        Ok(ProjectOccupancy(file))
    }
    pub fn peer_active(&self, project: &Path, slot: Slot) -> bool {
        let other = match slot {
            Slot::Primary => Slot::Secondary,
            Slot::Secondary => Slot::Primary,
        };
        self.occupancy(project, other)
            .is_ok_and(|file| match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(std::fs::TryLockError::WouldBlock) => true,
                Err(_) => false,
            })
    }

    pub fn ensure_writer(&self, scope: &Scope, thread: &str, slot: Slot) -> io::Result<()> {
        // Without a second engine every conversation is the primary's, and a new
        // second engine starts only conversations routed to it.
        if slot == Slot::Primary && !self.selection.exists() {
            return Ok(());
        }
        if self.bind(scope, "native", thread, slot)? != slot {
            return Err(io::Error::other(
                "The conversation is active on another OX host release",
            ));
        }
        Ok(())
    }
    fn path(&self, key: &impl serde::Serialize) -> io::Result<PathBuf> {
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, key)?;
        Ok(self.directory.join(hex::encode(hash.finalize())))
    }

    pub fn owner(&self, scope: &Scope, kind: &str, id: &str) -> io::Result<Option<Slot>> {
        self.read(&self.path(&(kind, scope, id))?)
    }

    /// The owner of a native conversation when the request names no project or route.
    pub fn thread_owner(&self, thread: &str) -> io::Result<Option<Slot>> {
        self.read(&self.thread_path(thread))
    }

    /// The engines that own a recorded conversation whose ID starts with
    /// `prefix`, for a message that names a thread by a unique prefix.
    pub fn prefix_owners(&self, prefix: &str) -> io::Result<Vec<(String, Slot)>> {
        let start = format!("thread-{}", hex::encode(prefix));
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str().filter(|n| n.starts_with(&start)) else {
                continue;
            };
            let Some(thread) = hex::decode(&name["thread-".len()..])
                .ok()
                .and_then(|id| String::from_utf8(id).ok())
            else {
                continue;
            };
            if let Some(slot) = self.read(&self.directory.join(name))? {
                found.push((thread, slot));
            }
        }
        Ok(found)
    }

    /// Named by the thread ID itself, so a prefix finds it.
    fn thread_path(&self, thread: &str) -> PathBuf {
        self.directory
            .join(format!("thread-{}", hex::encode(thread)))
    }

    /// The engine that serves a worker gateway the host does not run. Its job numbers
    /// come from that engine's ledger, so every call from the gateway goes there.
    pub fn bind_gateway(
        &self,
        caller: &ox_desk_core::origin::ExternalCaller,
        selected: Slot,
    ) -> io::Result<Slot> {
        self.bind_path(&self.path(&("gateway", caller))?, selected)
    }
    pub fn gateway_owner(
        &self,
        caller: &ox_desk_core::origin::ExternalCaller,
    ) -> io::Result<Option<Slot>> {
        self.read(&self.path(&("gateway", caller))?)
    }

    fn read(&self, path: &Path) -> io::Result<Option<Slot>> {
        match File::open(path) {
            Ok(f) => Ok(Some(serde_json::from_reader(f)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn bind(&self, scope: &Scope, kind: &str, id: &str, selected: Slot) -> io::Result<Slot> {
        let owner = self.bind_path(&self.path(&(kind, scope, id))?, selected)?;
        if kind == "native" {
            // Thread IDs are unique across projects. The first binding decides both.
            self.bind_path(&self.thread_path(id), owner)?;
        }
        Ok(owner)
    }

    fn bind_path(&self, path: &Path, selected: Slot) -> io::Result<Slot> {
        if let Some(owner) = self.read(path)? {
            return Ok(owner);
        }
        let mut record = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(record.as_file_mut(), &selected)?;
        record.flush()?;
        record.as_file().sync_all()?;
        match record.persist_noclobber(path) {
            Ok(_) => {
                File::open(&self.directory)?.sync_all()?;
                Ok(selected)
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => self
                .read(path)?
                .ok_or_else(|| io::Error::other("The conversation owner disappeared")),
            Err(e) => Err(e.error),
        }
    }
}
