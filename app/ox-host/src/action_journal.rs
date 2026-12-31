//! Write-ahead receipts for requests that can submit work or resolve an approval.
//! The filename binds the request ID to its project and route. No prompts,
//! images, approval tokens or tool output are written here.
use ox_desk_core::{
    actions::Action,
    host_protocol::{Scope, Server},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Record {
    digest: [u8; 32],
    #[serde(default)]
    accepted: bool,
    #[serde(default)]
    thread: Option<String>,
    #[serde(default)]
    failed: bool,
}

pub(crate) struct Journal {
    root: PathBuf,
}

pub(crate) enum Admission {
    New,
    Accepted(Option<String>),
}

fn key_path(root: &Path, scope: &Scope, id: &str) -> io::Result<PathBuf> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(scope, id))?;
    Ok(root.join(hex::encode(hash.finalize())))
}

pub(crate) fn needs_receipt(action: &Action) -> bool {
    matches!(
        action,
        Action::Checkpoint(..)
            | Action::QueuePrompt(..)
            | Action::PromoteQueuedPrompt(..)
            | Action::SendText(..)
            | Action::SendImages(..)
            | Action::Submit(_)
            | Action::ForkThread(_)
            | Action::NativeCommand(..)
            | Action::PaletteCommand(..)
            | Action::ExecuteCommand(_)
            | Action::AnswerAsk(..)
            | Action::AnswerQuestions(..)
            | Action::AnswerOpenCodeQuestions(..)
    )
}

impl Journal {
    pub(crate) fn open(state: &Path) -> io::Result<Self> {
        let root = state.join("action-receipts-v1");
        ox_host_service::private_directory(&root)?;
        File::open(state)?.sync_all()?;
        Ok(Self { root })
    }

    pub(crate) fn exists(state: &Path, scope: &Scope, id: &str) -> io::Result<bool> {
        key_path(&state.join("action-receipts-v1"), scope, id)?.try_exists()
    }

    pub(crate) fn claim(&self, scope: &Scope, id: &str, digest: [u8; 32]) -> io::Result<Admission> {
        let path = key_path(&self.root, scope, id)?;
        let record = Record {
            digest,
            accepted: false,
            thread: None,
            failed: false,
        };
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(tmp.as_file_mut(), &record)?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&path) {
            Ok(_) => {
                File::open(&self.root)?.sync_all()?;
                Ok(Admission::New)
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                let saved: Record = serde_json::from_reader(File::open(path)?)?;
                if saved.digest != digest {
                    Err(io::Error::other(
                        "Action ID was reused for a different request",
                    ))
                } else if saved.failed {
                    Err(io::Error::other(
                        "The earlier request failed. Check the conversation before sending a new request.",
                    ))
                } else if saved.accepted {
                    Ok(Admission::Accepted(saved.thread))
                } else {
                    Err(io::Error::other(
                        "The earlier request may have reached the runtime. Its outcome is unknown. Check the conversation before trying again.",
                    ))
                }
            }
            Err(e) => Err(e.error),
        }
    }

    /// A synchronous refusal leaves the request ID available, as it was before
    /// durable receipts. A crash before we have a disposition leaves the claim.
    pub(crate) fn refused(&self, scope: &Scope, id: &str) -> io::Result<()> {
        std::fs::remove_file(key_path(&self.root, scope, id)?)?;
        File::open(&self.root)?.sync_all()
    }

    pub(crate) fn observe(&self, scope: &Scope, reply: &Server) -> io::Result<()> {
        let id = match reply {
            Server::Ack { id } | Server::Opened { id, .. } | Server::Error { id: Some(id), .. } => {
                id
            }
            _ => return Ok(()),
        };
        let path = key_path(&self.root, scope, id)?;
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut saved: Record = serde_json::from_reader(file)?;
        match reply {
            Server::Opened { thread, .. } => {
                saved.thread = Some(thread.clone());
                saved.accepted = true;
            }
            Server::Ack { .. } => saved.accepted = true,
            Server::Error { .. } => saved.failed = true,
            _ => unreachable!(),
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(tmp.as_file_mut(), &saved)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        File::open(&self.root)?.sync_all()
    }
}

pub(crate) fn routine_dispatch(entry: &crate::routines::Execution) -> String {
    if entry.definition.steps.is_empty() {
        format!("routine:{}", uuid::Uuid::new_v4())
    } else {
        format!(
            "routine:{}:step:{}",
            entry.run.id,
            entry.run.step_results.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;

    #[test]
    fn an_interrupted_dispatch_is_never_replayed_and_a_known_open_survives_restart() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: "/work".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let old = Journal::open(root.path()).unwrap();
        assert!(matches!(
            old.claim(&scope, "new", [1; 32]),
            Ok(Admission::New)
        ));
        let new = Journal::open(root.path()).unwrap();
        assert!(
            matches!(new.claim(&scope, "new", [1;32]), Err(e) if e.to_string().contains("unknown"))
        );
        old.observe(
            &scope,
            &Server::Opened {
                id: "new".into(),
                scope: scope.clone(),
                thread: "one".into(),
            },
        )
        .unwrap();
        assert!(
            matches!(new.claim(&scope, "new", [1;32]), Ok(Admission::Accepted(Some(t))) if t == "one")
        );
        assert!(new.claim(&scope, "new", [2; 32]).is_err());
    }
}
