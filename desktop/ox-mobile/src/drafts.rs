//! Text-only conversation composer drafts for this phone.
//!
//! The core module owns the bounded JSON format and the pairing/scope keys.
//! This wrapper supplies the app-private path and, on iOS, native file
//! protection and backup exclusion.

use ox_desk_core::{
    conversation_drafts::{self, DraftFile, SavedDraft},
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

    pub(crate) fn restore(&self, scope: &Scope) -> Vec<SavedDraft> {
        DraftFile::load(&self.path, &self.identity)
            .map(|file| file.for_scope(scope).collect())
            .unwrap_or_default()
    }

    pub(crate) fn replace_scope(
        &self,
        scope: &Scope,
        drafts: impl IntoIterator<Item = (Option<String>, String)>,
    ) -> io::Result<()> {
        let mut file = DraftFile::load(&self.path, &self.identity)?;
        file.replace_scope(scope, drafts);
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

    pub(crate) fn clear(&self) -> io::Result<()> {
        conversation_drafts::remove(&self.path)
    }
}
