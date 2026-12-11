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
    Scope,
}

pub fn target(action: &Action) -> Target<'_> {
    use Action::*;
    match action {
        OpenCatalogRow(row) | ConfirmAliasAndResume(row) => Target::Conversation(&row.id),
        SelectThread(id)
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
        | DismissError(id) => Target::Conversation(id),
        StartWorker(s) => Target::Conversation(&s.parent),
        StartHandoff(s) => Target::Conversation(&s.source),
        MoveSession(s) => Target::Conversation(&s.thread),
        AnswerAsk(id, _) | AnswerQuestions(id, _) | AnswerOpenCodeQuestions(id, _) => {
            Target::Approval(id)
        }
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
        | TerminalText(id, _) => id.as_deref().map_or(Target::Draft, Target::Conversation),
        NewDraft | SetNextAccess(_) => Target::Draft,
        PaletteSearch(_) | PaletteMore | SearchThreads(_) | MoreThreads | DismissNotice
        | ReadAccountLimits | InjectHandoff(..) | CancelMove(_) | CheckMove(_) | RetryMove(_) => {
            Target::Scope
        }
    }
}

pub struct Ownership {
    directory: PathBuf,
}

impl Ownership {
    pub fn open(state: &Path) -> io::Result<Self> {
        let directory = state.join("session-owners-v1");
        ox_host_service::private_directory(&directory)?;
        Ok(Self { directory })
    }

    pub fn ensure_writer(&self, scope: &Scope, thread: &str, slot: Slot) -> io::Result<()> {
        if self.bind(scope, "native", thread, slot)? != slot {
            return Err(io::Error::other(
                "The conversation is active on another OX host release",
            ));
        }
        Ok(())
    }
    fn path(&self, scope: &Scope, kind: &str, id: &str) -> io::Result<PathBuf> {
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &(kind, scope, id))?;
        Ok(self.directory.join(hex::encode(hash.finalize())))
    }

    pub fn owner(&self, scope: &Scope, kind: &str, id: &str) -> io::Result<Option<Slot>> {
        let path = self.path(scope, kind, id)?;
        match File::open(path) {
            Ok(f) => Ok(Some(serde_json::from_reader(f)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn bind(&self, scope: &Scope, kind: &str, id: &str, selected: Slot) -> io::Result<Slot> {
        if let Some(owner) = self.owner(scope, kind, id)? {
            return Ok(owner);
        }
        let path = self.path(scope, kind, id)?;
        let mut record = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(record.as_file_mut(), &selected)?;
        record.flush()?;
        record.as_file().sync_all()?;
        match record.persist_noclobber(path) {
            Ok(_) => {
                let dir = File::open(&self.directory)?;
                use std::os::fd::AsRawFd;
                if unsafe { libc::fsync(dir.as_raw_fd()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(selected)
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => self
                .owner(scope, kind, id)?
                .ok_or_else(|| io::Error::other("The conversation owner disappeared")),
            Err(e) => Err(e.error),
        }
    }
}
