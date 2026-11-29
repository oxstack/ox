//! Text-only conversation composer drafts for this phone.
//!
//! The core module owns the bounded JSON format and the pairing/scope keys.
//! This wrapper supplies the app-private path and, on iOS, native file
//! protection and backup exclusion.

use ox_desk_core::{
    conversation_drafts::{self, DraftFile, SavedDraft, SavedRestore},
    host_protocol::Scope,
};
use std::{io, path::PathBuf};

const FILE: &str = "composer-drafts.json";

pub(crate) struct DraftStorage {
    identity: String,
    path: PathBuf,
}

impl DraftStorage {
    pub(crate) fn open(identity: String) -> io::Result<Self> {
        Ok(Self {
            identity,
            path: crate::storage::path(FILE)?,
        })
    }

    pub(crate) fn identity(&self) -> &str {
        &self.identity
    }

    /// The saved composer texts and the host restore identities already
    /// applied for `scope`, from one read of the file.
    pub(crate) fn restore(&self, scope: &Scope) -> (Vec<SavedDraft>, Vec<SavedRestore>) {
        match DraftFile::load(&self.path, &self.identity) {
            Ok(file) => (
                file.for_scope(scope).collect(),
                file.restored_for_scope(scope).collect(),
            ),
            Err(_) => (vec![], vec![]),
        }
    }

    pub(crate) fn replace_scope(
        &self,
        scope: &Scope,
        drafts: impl IntoIterator<Item = (Option<String>, String)>,
        restored: impl IntoIterator<Item = (String, String)>,
    ) -> io::Result<()> {
        let mut file = DraftFile::load(&self.path, &self.identity)?;
        file.replace_scope(scope, drafts);
        file.replace_restored(scope, restored);
        file.save(&self.path)?;
        if let Err(error) = crate::storage::protect(&self.path) {
            let _ = conversation_drafts::remove(&self.path);
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn remove(&self, scope: &Scope, thread: Option<&str>) -> io::Result<()> {
        let mut file = DraftFile::load(&self.path, &self.identity)?;
        file.remove(scope, thread);
        file.save(&self.path)?;
        if let Err(error) = crate::storage::protect(&self.path) {
            let _ = conversation_drafts::remove(&self.path);
            return Err(error);
        }
        Ok(())
    }

    /// Remove the one-file draft store, but only when it records this exact
    /// pairing identity. A file left by another pairing is not this phone's to
    /// delete, and a missing file needs no removal.
    pub(crate) fn clear(&self) -> io::Result<()> {
        conversation_drafts::remove_if_identity(&self.path, &self.identity).map(|_| ())
    }
}
