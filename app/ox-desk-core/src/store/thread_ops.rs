//! Native thread actions retain the originating selection across asynchronous replies.
use super::{Pending, Store};
use crate::codex::{
    reply::Reply,
    request::{Call, ThreadCommand},
};
use std::io;

#[derive(Debug)]
pub(crate) enum ThreadOperation {
    Rename(String),
    Archive,
    Fork,
    Before(String),
    ForkThenRead(String),
    ReadFork(String, Box<crate::codex::history::ResumedThread>),
    RollbackFork(String, Box<crate::codex::history::ResumedThread>),
}
#[derive(Debug)]
pub(super) struct PendingOp {
    id: String,
    selection: u64,
    op: ThreadOperation,
}

impl PendingOp {
    pub(super) fn is_fork(&self) -> bool {
        !matches!(
            self.op,
            ThreadOperation::Archive | ThreadOperation::Rename(_)
        )
    }
}
impl Store {
    /// Rewind on a new native branch so a rejected rollback leaves the source intact.
    pub fn fork_before_turn(&mut self, id: &str, turn: &str) -> io::Result<()> {
        let caps = self.command_caps(Some(id));
        let op = if caps.fork_before_turn {
            ThreadOperation::Before(turn.into())
        } else if caps.methods.contains("thread/rollback") {
            ThreadOperation::ForkThenRead(turn.into())
        } else {
            return Err(io::Error::other("No native boundary operation available"));
        };
        self.manage_thread(id, op)
    }
    pub fn can_edit_thread_metadata(&self) -> bool {
        if let Some(remote) = self.remote() {
            return remote.scope_caps.iter().any(|x| x == "edit_metadata");
        }
        !self.is_session_scoped() && !self.is_antigravity() && !self.is_opencode()
    }
    pub fn can_manage_thread(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "fork");
        }
        if self.is_antigravity() {
            return self.antigravity_can_fork(id)
                && self.catalog.get(id).is_some_and(|r| !r.worker);
        }
        // A session another client is running can still be forked into a new OX one.
        (self.can_change_access(id) || self.is_native_live(id))
            && self.catalog.get(id).is_some_and(|r| !r.worker)
            && !self
                .pending
                .values()
                .any(|(_, p)| matches!(p,Pending::ThreadOp(p) if p.id==id))
    }
    pub(crate) fn manage_thread(&mut self, id: &str, op: ThreadOperation) -> io::Result<()> {
        if !self.can_manage_thread(id) {
            return Err(io::Error::other("Select an idle thread to change it"));
        }
        if matches!(op, ThreadOperation::Archive) && self.is_native_live(id) {
            return Err(io::Error::other(
                "Another client is running this thread; it can't be archived from here",
            ));
        }
        if self.is_antigravity() {
            return match op {
                ThreadOperation::Fork => self.antigravity_fork(id),
                _ => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "This Antigravity session action is unavailable",
                )),
            };
        }
        if self.is_session_scoped() {
            return match op {
                ThreadOperation::Fork => self.claude_fork(id),
                _ => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "This Claude session action is unavailable",
                )),
            };
        }
        let call = match &op {
            ThreadOperation::Rename(name) if name.trim().is_empty() => {
                return Err(io::Error::other("Enter a thread name"));
            }
            ThreadOperation::Rename(name) => Call::Command {
                thread: id.into(),
                command: ThreadCommand::Rename(name.trim().into()),
            },
            ThreadOperation::Archive => Call::Archive(id.into()),
            ThreadOperation::ReadFork(..) | ThreadOperation::RollbackFork(..) => {
                return Err(io::Error::other("Unexpected checkpoint continuation"));
            }
            ThreadOperation::Fork
            | ThreadOperation::Before(_)
            | ThreadOperation::ForkThenRead(_) => Call::Fork {
                before_turn: if let ThreadOperation::Before(turn) = &op {
                    Some(turn.clone())
                } else {
                    None
                },
                preset: self.host_start_access(id),
                thread: id.into(),
                project: self
                    .catalog
                    .get(id)
                    .expect("verified catalog thread")
                    .cwd
                    .clone(),
                model: self.transcripts[id].model.clone(),
                provider: self.profile.provider.clone(),
            },
        };
        self.request(
            call,
            Pending::ThreadOp(PendingOp {
                id: id.into(),
                selection: self.selection,
                op,
            }),
        )
    }
    pub(super) fn finish_thread_op(&mut self, op: PendingOp, reply: Reply) -> io::Result<()> {
        match (op.op, reply) {
            // Codex publishes the authoritative name and archive state.
            (ThreadOperation::Rename(_) | ThreadOperation::Archive, Reply::Acknowledged) => Ok(()),
            (ThreadOperation::ReadFork(turn, fork), Reply::Read(read, Some(page)))
                if read.thread.id == fork.thread.id =>
            {
                let count =
                    page.data.iter().position(|t| t.id == turn).ok_or_else(|| {
                        io::Error::other("The checkpoint is absent from the fork")
                    })? + 1;
                self.request(
                    Call::Rollback {
                        thread: fork.thread.id.clone(),
                        count,
                    },
                    Pending::ThreadOp(PendingOp {
                        op: ThreadOperation::RollbackFork(turn, fork),
                        ..op
                    }),
                )
            }
            (ThreadOperation::RollbackFork(turn, mut fork), Reply::Read(read, Some(page)))
                if read.thread.id == fork.thread.id =>
            {
                if page.data.iter().any(|t| t.id == turn) {
                    return Err(io::Error::other("Codex did not rewind the fork"));
                }
                fork.initial_turns_page = Some(page);
                self.finish_thread_op(
                    PendingOp {
                        op: ThreadOperation::Fork,
                        ..op
                    },
                    Reply::Opened(fork),
                )
            }
            (
                kind @ (ThreadOperation::Fork
                | ThreadOperation::Before(_)
                | ThreadOperation::ForkThenRead(_)),
                Reply::Opened(fork),
            ) => {
                let id = fork.thread.id.clone();
                if id == op.id {
                    return Err(io::Error::other(
                        "Codex returned the source thread for the fork",
                    ));
                }
                if let Some(alias) = self.expected_alias(&op.id).map(str::to_owned) {
                    self.authorized_models.insert(id.clone(), alias);
                }
                if let Err(err) = self.verify_opened(&id, &fork) {
                    self.authorized_models.remove(&id);
                    return Err(err);
                }
                if let ThreadOperation::ForkThenRead(turn) = kind {
                    return self.request(
                        Call::ReadFullHistory(id),
                        Pending::ThreadOp(PendingOp {
                            op: ThreadOperation::ReadFork(turn, fork),
                            ..op
                        }),
                    );
                }
                self.host_opened = Some(id.clone());
                // The fork produces thread/started. History loads directly from the new thread.
                if self.selected() == Some(&op.id) && self.selection == op.selection {
                    self.selection += 1;
                    self.selected = Some(id.clone());
                    self.mark_loading(&id);
                    self.checked_resume(&id, *fork);
                }
                Ok(())
            }
            _ => Err(io::Error::other("Unexpected reply to the thread action")),
        }
    }
}
