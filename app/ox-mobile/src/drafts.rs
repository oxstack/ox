//! Text-only conversation composer drafts for one paired host.
//!
//! The core module owns the bounded JSON format and the pairing/scope keys.
//! This wrapper supplies an app-private file for each local pairing reference,
//! keyed by the same per-credential identity envelope as before, so switching
//! hosts keeps one host's text out of another's. On iOS it also applies native
//! file protection and backup exclusion.
//!
//! The file name is derived from the pairing reference only after it has been
//! checked against the shape the pairing code generates (32 lowercase hex
//! digits). A value that does not match is refused, so a stored reference can
//! never add a path separator, a parent directory or another host's name.
//!
//! An older build wrote every draft into one `composer-drafts.json`. The first
//! time the credential that wrote it opens its own file, that file is adopted
//! only when its recorded identity matches, in the order: write and sync the
//! new file, then remove the old one. A crash between the two leaves the old
//! file for the next launch to finish, and a foreign file is never adopted or
//! deleted.
//!
//! Older clients can freely rewrite drafts and text-only unconfirmed sends.
//! Durable requests and their attachments live separately under each pairing.

mod outbox;

use ox_desk_core::{
    conversation_drafts::{self, DraftFile, SavedDraft, SavedRestore},
    host_protocol::Scope,
    store::replica::UnconfirmedSend,
    unconfirmed_sends::{self, UnconfirmedFile},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The single file older builds wrote. It is only ever adopted by the
/// credential whose identity it records.
const LEGACY_FILE: &str = "composer-drafts.json";
const PREFIX: &str = "composer-drafts-";
const STASH_PREFIX: &str = "prompt-stash-";
const SENDS_PREFIX: &str = "unconfirmed-sends-";
const SUFFIX: &str = ".json";
/// Pairing references are the 16 random bytes the pairing code generates,
/// written as 32 lowercase hexadecimal digits.
const PAIRING_ID_LEN: usize = 32;

/// The registry may reuse a pairing reference for a new credential at the same
/// origin. The in-memory cache has the same credential boundary as disk.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct DraftKey {
    pub(crate) pairing: String,
    pub(crate) credential: String,
    pub(crate) scope: Scope,
}

type Saved = (Vec<SavedDraft>, Vec<SavedRestore>, Vec<UnconfirmedSend>);

#[derive(Clone)]
pub(crate) struct DraftStorage {
    identity: String,
    path: PathBuf,
    stash: PathBuf,
    sends: PathBuf,
    outbox: outbox::Storage,
}

impl DraftStorage {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    fn save_stash(
        &self,
        scope: &Scope,
        entries: ox_desk_core::mentions::StashEntries,
    ) -> io::Result<()> {
        let mut file = ox_desk_core::mentions::PromptStash::load(&self.stash, &self.identity)?;
        file.replace(scope, entries);
        file.save(&self.stash)?;
        if self.stash.exists()
            && let Err(error) = protect(&self.stash)
        {
            let _ = conversation_drafts::remove(&self.stash);
            return Err(error);
        }
        Ok(())
    }
    /// Open the drafts of one pairing. The path is app-private storage; the
    /// identity is the per-credential value already recorded in the file's
    /// envelope.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn open(pairing: String, identity: String) -> io::Result<Self> {
        Self::open_in(&crate::storage::directory()?, &pairing, &identity)
    }

    fn open_in(directory: &Path, pairing: &str, identity: &str) -> io::Result<Self> {
        let storage = Self {
            identity: identity.to_owned(),
            path: directory.join(draft_file_name(pairing)?),
            stash: directory.join(file_name(STASH_PREFIX, pairing)?),
            sends: directory.join(sends_file_name(pairing)?),
            outbox: outbox::Storage::open(
                directory.join(format!("{}{pairing}", outbox::PREFIX)),
                identity,
            ),
        };
        storage.adopt_legacy(&directory.join(LEGACY_FILE));
        let _ =
            ox_desk_core::mentions::PromptStash::remove_unless_identity(&storage.stash, identity);
        let _ = unconfirmed_sends::remove_unless_identity(&storage.sends, identity);
        Ok(storage)
    }

    /// The saved composer texts, the host restore identities already applied
    /// and the sends the host never confirmed for `scope`.
    pub(crate) fn restore(&self, scope: &Scope) -> Saved {
        let mut sends = UnconfirmedFile::load(&self.sends, &self.identity)
            .map(|file| file.for_scope(scope))
            .unwrap_or_default();
        sends.extend(self.outbox.restore(scope).unwrap_or_default());
        let (mut drafts, restored) = match DraftFile::load(&self.path, &self.identity) {
            Ok(file) => (
                file.for_scope(scope).collect(),
                file.restored_for_scope(scope).collect(),
            ),
            Err(_) => (Vec::new(), Vec::new()),
        };
        // The app closed after the message was recorded as sent and before its
        // draft was removed. It is one message.
        drafts.retain(|draft: &SavedDraft| {
            !sends
                .iter()
                .any(|send| send.thread.as_deref() == draft.thread() && send.text == draft.text())
        });
        (drafts, restored, sends)
    }

    /// A message moves between the two files, so one that arrives in the sends
    /// is written there before the drafts let go of it, and one that leaves is
    /// removed only once the drafts are written.
    pub(crate) fn replace_scope(
        &self,
        scope: &Scope,
        drafts: impl IntoIterator<Item = (Option<String>, String)>,
        restored: impl IntoIterator<Item = (String, String)>,
        unconfirmed: impl IntoIterator<Item = UnconfirmedSend>,
    ) -> io::Result<()> {
        let sends: Vec<_> = unconfirmed.into_iter().collect();
        self.outbox.replace(scope, &sends, || {
            let unconfirmed = sends.iter().filter(|s| s.outbox.is_none()).cloned();
            let mut file = DraftFile::load(&self.path, &self.identity)?;
            file.replace_scope(scope, drafts);
            file.replace_restored(scope, restored);
            let before = UnconfirmedFile::load(&self.sends, &self.identity)?;
            let mut after = before.clone();
            after.replace_scope(scope, unconfirmed);
            let old = before.for_scope(scope);
            let new = after.for_scope(scope);
            let mut written = before;
            if new.iter().any(|send| !old.contains(send)) {
                let leaving = old.into_iter().filter(|send| !new.contains(send));
                written.replace_scope(scope, leaving.chain(new.iter().cloned()));
                self.save_sends(&written)?;
            }
            file.save(&self.path)?;
            if let Err(error) = protect(&self.path) {
                let _ = conversation_drafts::remove(&self.path);
                return Err(error);
            }
            if written != after {
                self.save_sends(&after)?;
            }
            Ok(())
        })
    }

    fn save_sends(&self, sends: &UnconfirmedFile) -> io::Result<()> {
        sends.save(&self.sends)?;
        if self.sends.exists()
            && let Err(error) = protect(&self.sends)
        {
            let _ = conversation_drafts::remove(&self.sends);
            return Err(error);
        }
        Ok(())
    }

    /// Remove the files of a pairing that is being forgotten, without needing
    /// the current credential. The reference is validated before it becomes a
    /// path.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn clear_pairing(pairing: &str) -> io::Result<()> {
        Self::clear_pairing_in(&crate::storage::directory()?, pairing)
    }

    fn clear_pairing_in(directory: &Path, pairing: &str) -> io::Result<()> {
        conversation_drafts::remove(&directory.join(file_name(STASH_PREFIX, pairing)?))?;
        let dir = directory.join(format!("{}{pairing}", outbox::PREFIX));
        if dir.try_exists()? {
            fs::remove_dir_all(dir)?;
        }
        let sends = conversation_drafts::remove(&directory.join(sends_file_name(pairing)?));
        conversation_drafts::remove(&directory.join(draft_file_name(pairing)?))?;
        sends
    }

    /// Explicitly discard every draft file this phone can identify: the legacy
    /// single file and every file whose name is exactly one validated pairing
    /// reference. Unrelated files in the app-private directory are left alone,
    /// and no name can address another directory.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn reset_all() -> io::Result<()> {
        Self::reset_all_in(&crate::storage::directory()?)
    }

    fn reset_all_in(directory: &Path) -> io::Result<()> {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name
                .strip_prefix(outbox::PREFIX)
                .is_some_and(pairing_is_valid)
            {
                fs::remove_dir_all(entry.path())?;
            } else if name == LEGACY_FILE || pairing_from_file_name(name).is_some() {
                // A file that disappeared between the read and the remove is
                // already in the state the reset wants.
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    /// A file left by another credential for this same pairing is not this
    /// credential's text, so it is removed before anything could read it. Then
    /// the legacy single file is adopted only for the credential that wrote it.
    /// Both steps are best effort: a failure leaves the files in place and the
    /// next launch retries.
    fn adopt_legacy(&self, legacy: &Path) {
        match conversation_drafts::stored_identity(&self.path) {
            Ok(Some(stored)) if stored != self.identity => {
                let _ = conversation_drafts::remove(&self.path);
            }
            Ok(None) => {
                // Malformed or unknown-version: unusable for any credential.
                let _ = conversation_drafts::remove(&self.path);
            }
            // A transient read failure keeps the file untouched.
            Ok(Some(_)) | Err(_) => {}
        }
        let _ = adopt_legacy(legacy, &self.path, &self.identity);
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn protect(path: &Path) -> io::Result<()> {
    crate::storage::protect(path)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn protect(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Only offline submission requires a durable copy. Keep the prepared request
/// ID for online dispatch and avoid masking a transport error with a warning.
pub(crate) fn dispatch_online(
    saved: io::Result<()>,
    dispatch: impl FnOnce() -> bool,
) -> (bool, Option<io::Error>) {
    if !dispatch() {
        return (false, None);
    }
    let warning = saved.err().map(|error| {
        io::Error::other(format!(
            "Could not save a recovery copy. Check the conversation before retrying. {error}"
        ))
    });
    (true, warning)
}

enum DraftWriteOp {
    Stage(ox_desk_core::mentions::ImageInput),
    Unstage(ox_desk_core::mentions::ImageInput),
    #[cfg(any(target_os = "ios", target_os = "android"))]
    Stash(Scope, ox_desk_core::mentions::StashEntries),
    ReplaceScope {
        scope: Scope,
        drafts: Vec<(Option<String>, String)>,
        restored: Vec<(String, String)>,
        unconfirmed: Vec<UnconfirmedSend>,
        done: Option<flume::Sender<io::Result<()>>>,
    },
    Flush(flume::Sender<()>),
}

/// Ordered background worker for draft persistence.
///
/// Snapshots are enqueued without blocking the foreground UI thread, and executed
/// strictly in FIFO order on a single worker thread so file writes and iOS file
/// protection never race or stall touch/scroll rendering. Dropping the writer
/// drains all queued operations cleanly.
pub(crate) struct DraftWriter {
    storage: DraftStorage,
    tx: Option<flume::Sender<DraftWriteOp>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DraftWriter {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn stash(&self, scope: &Scope, store: &ox_desk_core::store::Store) {
        let entries = store.stash_entries();
        if let Some(tx) = &self.tx {
            let _ = tx.send(DraftWriteOp::Stash(scope.clone(), entries));
        } else {
            let _ = self.storage.save_stash(scope, entries);
        }
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn restore_stash(&self, scope: &Scope, store: &mut ox_desk_core::store::Store) {
        if let Ok(saved) =
            ox_desk_core::mentions::PromptStash::load(&self.storage.stash, &self.storage.identity)
        {
            saved.restore(scope, store);
        }
    }
    pub(crate) fn new(storage: DraftStorage) -> Self {
        let (tx, rx) = flume::unbounded::<DraftWriteOp>();
        let worker_storage = storage.clone();
        let worker = std::thread::Builder::new()
            .name("ox-mobile-drafts".into())
            .spawn(move || {
                while let Ok(op) = rx.recv() {
                    match op {
                        DraftWriteOp::Unstage(image) => worker_storage.outbox.unstage(&image),
                        DraftWriteOp::Stage(image) => {
                            let _ = worker_storage.outbox.stage(&image);
                        }
                        DraftWriteOp::ReplaceScope {
                            done,
                            scope,
                            drafts,
                            restored,
                            unconfirmed,
                        } => {
                            let result =
                                worker_storage.replace_scope(&scope, drafts, restored, unconfirmed);
                            if let Some(done) = done {
                                let _ = done.send(result);
                            }
                        }
                        #[cfg(any(target_os = "ios", target_os = "android"))]
                        DraftWriteOp::Stash(scope, entries) => {
                            let _ = worker_storage.save_stash(&scope, entries);
                        }
                        DraftWriteOp::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .ok();
        Self {
            storage,
            tx: worker.is_some().then_some(tx),
            worker,
        }
    }

    pub(crate) fn replace_scope(
        &self,
        scope: Scope,
        drafts: Vec<(Option<String>, String)>,
        restored: Vec<(String, String)>,
        unconfirmed: Vec<UnconfirmedSend>,
    ) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DraftWriteOp::ReplaceScope {
                done: None,
                scope,
                drafts,
                restored,
                unconfirmed,
            });
        } else {
            let _ = self
                .storage
                .replace_scope(&scope, drafts, restored, unconfirmed);
        }
    }

    pub(crate) fn stage(&self, image: &ox_desk_core::mentions::ImageInput) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DraftWriteOp::Stage(image.clone()));
        }
    }

    pub(crate) fn unstage(&self, image: &ox_desk_core::mentions::ImageInput) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(DraftWriteOp::Unstage(image.clone()));
        }
    }

    pub(crate) fn write_before_send(
        &self,
        scope: &Scope,
        drafts: Vec<(Option<String>, String)>,
        restored: Vec<(String, String)>,
        sends: Vec<UnconfirmedSend>,
    ) -> io::Result<()> {
        let Some(tx) = &self.tx else {
            return self.storage.replace_scope(scope, drafts, restored, sends);
        };
        let (done, result) = flume::bounded(1);
        tx.send(DraftWriteOp::ReplaceScope {
            scope: scope.clone(),
            drafts,
            restored,
            unconfirmed: sends,
            done: Some(done),
        })
        .map_err(|_| io::Error::other("Draft worker stopped"))?;
        result.recv().map_err(io::Error::other)?
    }
    /// Wait until every previously enqueued write has finished on disk.
    pub(crate) fn flush(&self) {
        if let Some(tx) = &self.tx {
            let (done_tx, done_rx) = flume::bounded(1);
            if tx.send(DraftWriteOp::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv();
            }
        }
    }

    pub(crate) fn restore(&self, scope: &Scope) -> Saved {
        self.flush();
        self.storage.restore(scope)
    }
}

impl Drop for DraftWriter {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Fold the single `composer-drafts.json` of an older build into the file of
/// the credential that wrote it.
///
/// The order is fixed so a crash cannot drop the only copy:
/// 1. the legacy file's recorded identity must be exactly `identity`;
/// 2. if the target does not exist, the legacy drafts are written to it;
/// 3. the target and its directory are synced;
/// 4. only then is the legacy file removed.
///
/// A crash after step 2 leaves an existing target, which the next launch syncs
/// and then removes the legacy file for. A crash before step 2 leaves the
/// legacy file alone. A legacy file with another identity is never read into
/// the target or deleted.
fn adopt_legacy(legacy: &Path, target: &Path, identity: &str) -> io::Result<bool> {
    let Some(stored) = conversation_drafts::stored_identity(legacy)? else {
        return Ok(false);
    };
    if stored != identity {
        return Ok(false);
    }
    if !target.exists() {
        let file = DraftFile::load(legacy, identity)?;
        if file.is_empty() {
            conversation_drafts::remove(legacy)?;
            return Ok(true);
        }
        file.save(target)?;
    } else if conversation_drafts::stored_identity(target)?.as_deref() != Some(identity) {
        // The target belongs to something else; the legacy copy must stay.
        return Ok(false);
    }
    sync(target)?;
    conversation_drafts::remove(legacy)?;
    Ok(true)
}

/// Sync one file and its directory. The drafts are only released from the
/// legacy file after this succeeds.
fn sync(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()?;
    if let Some(directory) = path.parent() {
        fs::File::open(directory)?.sync_all()?;
    }
    Ok(())
}

fn pairing_is_valid(pairing: &str) -> bool {
    pairing.len() == PAIRING_ID_LEN
        && pairing
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn draft_file_name(pairing: &str) -> io::Result<String> {
    file_name(PREFIX, pairing)
}

fn sends_file_name(pairing: &str) -> io::Result<String> {
    file_name(SENDS_PREFIX, pairing)
}

fn file_name(prefix: &str, pairing: &str) -> io::Result<String> {
    if !pairing_is_valid(pairing) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The pairing reference is not a local pairing identifier.",
        ));
    }
    Ok(format!("{prefix}{pairing}{SUFFIX}"))
}

fn pairing_from_file_name(name: &str) -> Option<&str> {
    let pairing = name
        .strip_prefix(PREFIX)
        .or_else(|| name.strip_prefix(STASH_PREFIX))
        .or_else(|| name.strip_prefix(SENDS_PREFIX))?
        .strip_suffix(SUFFIX)?;
    pairing_is_valid(pairing).then_some(pairing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        conversation_drafts::DraftFile,
        runtime::{Billing, Route, Runtime},
    };

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    fn scope(project: &str) -> Scope {
        Scope {
            project: PathBuf::from(project),
            route: Route {
                runtime: Runtime::Codex,
                billing: Billing::Subscription,
            },
        }
    }

    fn save_draft(storage: &DraftStorage, scope: &Scope, text: &str) {
        storage
            .replace_scope(scope, [(None, text.to_owned())], [], [])
            .unwrap();
    }

    #[test]
    fn a_reused_pairing_reference_does_not_restore_the_old_credential_cache() {
        let old = DraftKey {
            pairing: A.to_owned(),
            credential: "previous-credential".into(),
            scope: scope("/work"),
        };
        let mut re_paired = old.clone();
        re_paired.credential = "replacement-credential".into();
        let mut other_host = old.clone();
        other_host.pairing = B.to_owned();
        let mut cache = std::collections::HashMap::from([(old, "unsent draft")]);

        assert_eq!(cache.remove(&re_paired), None);
        assert_eq!(cache.remove(&other_host), None);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn pairing_references_are_checked_before_they_become_paths() {
        assert_eq!(
            draft_file_name(A).unwrap(),
            "composer-drafts-0123456789abcdef0123456789abcdef.json"
        );
        for bad in [
            "",
            "../escape",
            "0123456789abcdef",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcde/",
            "0123456789abcdef0123456789abcdef/..",
        ] {
            assert!(
                draft_file_name(bad).is_err(),
                "{bad:?} must not become a path"
            );
        }
        assert_eq!(
            pairing_from_file_name("composer-drafts-0123456789abcdef0123456789abcdef.json"),
            Some(A)
        );
        assert_eq!(pairing_from_file_name("composer-drafts-../x.json"), None);
        assert_eq!(
            pairing_from_file_name("other-0123456789abcdef0123456789abcdef.json"),
            None
        );
    }

    #[test]
    fn each_pairing_reads_only_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let a = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        let b = DraftStorage::open_in(dir.path(), B, "identity-b").unwrap();
        save_draft(&a, &scope, "only A");
        save_draft(&b, &scope, "only B");

        let a = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        let b = DraftStorage::open_in(dir.path(), B, "identity-b").unwrap();
        assert_eq!(
            a.restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["only A"]
        );
        assert_eq!(
            b.restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["only B"]
        );

        DraftStorage::clear_pairing_in(dir.path(), A).unwrap();
        assert!(a.restore(&scope).0.is_empty());
        assert_eq!(
            b.restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["only B"],
            "removing A leaves B alone"
        );
    }

    #[test]
    fn a_new_credential_for_the_same_pairing_does_not_read_the_old_text() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let old = DraftStorage::open_in(dir.path(), A, "old-identity").unwrap();
        save_draft(&old, &scope, "old credential text");
        std::fs::write(&old.stash, br#"{"identity":"old-identity","scopes":[]}"#).unwrap();

        let new = DraftStorage::open_in(dir.path(), A, "new-identity").unwrap();
        assert!(new.restore(&scope).0.is_empty());
        assert!(!new.stash.exists());
        save_draft(&new, &scope, "new credential text");
        let reloaded = DraftStorage::open_in(dir.path(), A, "new-identity").unwrap();
        assert_eq!(
            reloaded
                .restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["new credential text"]
        );
    }

    #[test]
    fn the_legacy_file_is_adopted_only_by_its_own_credential() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(LEGACY_FILE);
        let scope = scope("/p");
        let mut file = DraftFile::empty("identity-a");
        file.replace_scope(&scope, [(None, "legacy text".into())]);
        file.save(&legacy).unwrap();

        // Another pairing and another credential leave it untouched.
        let b = DraftStorage::open_in(dir.path(), B, "identity-b").unwrap();
        assert!(b.restore(&scope).0.is_empty());
        assert!(legacy.exists());

        let a = DraftStorage::open_in(dir.path(), A, "identity-b").unwrap();
        assert!(a.restore(&scope).0.is_empty());
        assert!(legacy.exists(), "identity-b is not the legacy identity");

        // The matching credential adopts it, then the legacy copy is gone.
        let a = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        assert_eq!(
            a.restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["legacy text"]
        );
        assert!(!legacy.exists());
    }

    #[test]
    fn a_crash_after_the_new_file_is_written_finishes_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(LEGACY_FILE);
        let target = dir.path().join(draft_file_name(A).unwrap());
        let scope = scope("/p");
        let mut file = DraftFile::empty("identity-a");
        file.replace_scope(&scope, [(None, "legacy text".into())]);
        file.save(&legacy).unwrap();
        // Simulate the crash: the new file exists, the old one was not removed.
        file.save(&target).unwrap();

        assert!(adopt_legacy(&legacy, &target, "identity-a").unwrap());
        assert!(!legacy.exists());
        let a = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        assert_eq!(
            a.restore(&scope)
                .0
                .iter()
                .map(|d| d.text())
                .collect::<Vec<_>>(),
            ["legacy text"]
        );
    }

    #[test]
    fn an_empty_legacy_file_is_removed_without_creating_a_target() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join(LEGACY_FILE);
        DraftFile::empty("identity-a").save(&legacy).unwrap();
        let target = dir.path().join(draft_file_name(A).unwrap());

        assert!(adopt_legacy(&legacy, &target, "identity-a").unwrap());
        assert!(!legacy.exists());
        assert!(!target.exists());
    }

    #[test]
    fn reset_removes_only_the_files_it_can_identify() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        DraftStorage::open_in(dir.path(), A, "identity-a")
            .unwrap()
            .replace_scope(&scope, [(None, "a".into())], [], [])
            .unwrap();
        DraftStorage::open_in(dir.path(), B, "identity-b")
            .unwrap()
            .replace_scope(&scope, [(None, "b".into())], [], [])
            .unwrap();
        DraftFile::empty("identity-a")
            .save(&dir.path().join(LEGACY_FILE))
            .unwrap();
        let unrelated = dir.path().join("paired-hosts.json");
        fs::write(&unrelated, b"keep me").unwrap();
        // A directory whose name only resembles a draft file must not make the
        // reset recurse or address anything outside the app-private directory.
        let escape_dir = dir.path().join("composer-drafts-..");
        fs::create_dir(&escape_dir).unwrap();
        let escape = escape_dir.join("escape.json");
        fs::write(&escape, b"keep me too").unwrap();
        // Use a third pairing name so this is a separate file on
        // case-insensitive filesystems.
        let uppercase = dir
            .path()
            .join("composer-drafts-555555555555ABCD555555555555abcd.json");
        fs::write(&uppercase, b"keep me as well").unwrap();

        DraftStorage::reset_all_in(dir.path()).unwrap();

        assert!(
            DraftStorage::open_in(dir.path(), A, "identity-a")
                .unwrap()
                .restore(&scope)
                .0
                .is_empty()
        );
        assert!(
            DraftStorage::open_in(dir.path(), B, "identity-b")
                .unwrap()
                .restore(&scope)
                .0
                .is_empty()
        );
        assert!(!dir.path().join(LEGACY_FILE).exists());
        assert!(unrelated.exists(), "reset must not remove unrelated files");
        assert!(escape.exists(), "reset must not follow a directory");
        assert!(
            uppercase.exists(),
            "an unvalidated name is not a draft file"
        );
    }

    #[test]
    fn draft_writer_preserves_fifo_order_and_flushes_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/work/ordered");
        let storage = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        {
            let writer = DraftWriter::new(storage.clone());
            writer.replace_scope(scope.clone(), vec![(None, "first".into())], vec![], vec![]);
            writer.replace_scope(
                scope.clone(),
                vec![
                    (None, "second".into()),
                    (Some("t1".into()), "thread draft".into()),
                ],
                vec![],
                vec![],
            );
            writer.replace_scope(
                scope.clone(),
                vec![(Some("t1".into()), "final thread draft".into())],
                vec![],
                vec![],
            );
            // Dropping `writer` must flush every queued write before returning.
        }
        let reloaded = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        let (drafts, _, _) = reloaded.restore(&scope);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].thread(), Some("t1"));
        assert_eq!(drafts[0].text(), "final thread draft");
    }

    #[test]
    fn a_send_is_on_disk_before_the_host_can_answer_and_leaves_when_it_does() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/work/sent");
        let storage = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        let writer = DraftWriter::new(storage.clone());
        let send = UnconfirmedSend {
            outbox: None,
            thread: Some("t1".into()),
            text: "do not lose me".into(),
            attachments: 0,
            seen: 1,
            after: None,
        };
        writer.replace_scope(
            scope.clone(),
            vec![(Some("t1".into()), "do not lose me".into())],
            vec![],
            vec![],
        );
        writer.replace_scope(scope.clone(), vec![], vec![], vec![send.clone()]);
        writer.flush();
        // Another process reads the file: the message is known to be sent,
        // and is not a draft to send again without a look.
        let (drafts, _, unconfirmed) = storage.restore(&scope);
        assert!(drafts.is_empty());
        assert_eq!(unconfirmed, [send]);
        writer.replace_scope(scope.clone(), vec![], vec![], vec![]);
        assert!(writer.restore(&scope).2.is_empty());
    }

    fn sent(text: &str) -> UnconfirmedSend {
        UnconfirmedSend {
            outbox: None,
            thread: Some("t1".into()),
            text: text.into(),
            attachments: 0,
            seen: 0,
            after: None,
        }
    }

    fn pending(n: usize, images: Vec<ox_desk_core::mentions::ImageInput>) -> UnconfirmedSend {
        use ox_desk_core::{
            mentions::{ComposerContext, QueuedPrompt},
            store::replica::Outbox,
        };
        let mut send = sent(&format!("follow up {n}"));
        send.attachments = images.len();
        send.outbox = Some(Outbox {
            rejection: None,
            request: format!("outbox-epoch-{n:016x}"),
            prompt: QueuedPrompt {
                id: format!("queue-{n}"),
                created_at: 123,
                text: send.text.clone(),
                attachments: images,
                contexts: vec![ComposerContext::FileRange {
                    path: "src/lib.rs".into(),
                    start_line: 1,
                    end_line: 2,
                    excerpt: "fn main() {}".into(),
                    note: Some("review".into()),
                }],
            },
        });
        send
    }

    #[test]
    fn full_upload_survives_restart_and_only_unreferenced_blobs_leave() {
        use ox_desk_core::mentions::{MAX_UPLOAD_BYTES, valid_uploads};
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        let writer = DraftWriter::new(storage.clone());
        let pdf = vec![42; 5 * 1024 * 1024];
        let mut png = vec![77; MAX_UPLOAD_BYTES - pdf.len()];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        let images = vec![
            crate::image_attachments::encode(&pdf, MAX_UPLOAD_BYTES, Some("plan.pdf"), false)
                .unwrap(),
            crate::image_attachments::encode(&png, MAX_UPLOAD_BYTES - pdf.len(), None, true)
                .unwrap(),
        ];
        assert!(valid_uploads(&images));
        for image in &images {
            writer.stage(image);
        }
        let other = pending(2, vec![images[0].clone()]);
        let full = pending(1, images);
        writer
            .write_before_send(&scope, vec![], vec![], vec![full.clone(), other.clone()])
            .unwrap();
        drop(writer);
        assert!(!storage.sends.exists());
        let root = dir.path().join(format!("mobile-outbox-{A}"));
        let index = root.join("mobile-outbox-v1.json");
        let blobs = root.join("mobile-outbox-blobs");
        assert!(fs::metadata(&index).unwrap().len() < 4096);
        assert_eq!(fs::read_dir(&blobs).unwrap().count(), 2);
        for bytes in [&pdf, &png] {
            let path = blobs.join(format!("{:x}.bin", Sha256::digest(bytes)));
            assert_eq!(&fs::read(&path).unwrap(), bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        let next = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        assert_eq!(next.restore(&scope).2, [full, other.clone()]);
        let mut other = other;
        other.outbox.as_mut().unwrap().rejection = Some("Turn ended".into());
        // Host ack removes only the PNG. Dismissing the second send releases the PDF.
        next.replace_scope(&scope, [], [], [other.clone()]).unwrap();
        assert_eq!(fs::read_dir(&blobs).unwrap().count(), 1);
        assert_eq!(next.restore(&scope).2, [other]);
        next.replace_scope(&scope, [], [], []).unwrap();
        assert_eq!(fs::read_dir(&blobs).unwrap().count(), 0);
        assert!(!index.exists());
    }

    #[test]
    fn unwritable_outbox_still_dispatches_online_and_keeps_prior_requests() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        let prior = pending(1, vec![]);
        storage
            .replace_scope(&scope, [], [], [prior.clone()])
            .unwrap();
        let writer = DraftWriter::new(storage);
        let blobs = dir
            .path()
            .join(format!("mobile-outbox-{A}/mobile-outbox-blobs"));
        fs::write(&blobs, b"not a directory").unwrap();
        let image = crate::image_attachments::encode(b"abc", 3, Some("note.txt"), false).unwrap();
        let new = pending(2, vec![image]);
        let saved =
            writer.write_before_send(&scope, vec![], vec![], vec![prior.clone(), new.clone()]);
        assert!(saved.is_err());
        let mut dispatched = Vec::new();
        let (sent, warning) = dispatch_online(saved, || {
            dispatched.push(new.clone());
            true
        });
        assert!(sent && warning.is_some());
        assert_eq!(dispatched, [new]);
        assert_eq!(writer.restore(&scope).2, [prior]);
    }

    #[test]
    fn failed_blob_restore_is_not_an_acknowledgement() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        let writer = DraftWriter::new(storage);
        let image = crate::image_attachments::encode(b"abc", 3, Some("note.txt"), false).unwrap();
        let blobs = dir
            .path()
            .join(format!("mobile-outbox-{A}/mobile-outbox-blobs"));
        writer.stage(&image);
        writer.unstage(&image);
        writer.flush();
        assert_eq!(fs::read_dir(&blobs).unwrap().count(), 0);
        let first = pending(1, vec![image]);
        let second = pending(2, vec![]);
        writer
            .write_before_send(&scope, vec![], vec![], vec![first.clone(), second.clone()])
            .unwrap();
        drop(writer);
        let blob = fs::read_dir(blobs).unwrap().next().unwrap().unwrap().path();
        fs::write(&blob, b"bad").unwrap();
        let next = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        assert_eq!(next.restore(&scope).2, [second]);
        next.replace_scope(&scope, [], [], []).unwrap();
        fs::write(blob, b"abc").unwrap();
        assert_eq!(next.restore(&scope).2, [first]);
    }

    #[test]
    fn legacy_rewrite_leaves_all_durable_sends_and_future_fields_intact() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        let doc = crate::image_attachments::encode(b"abc", 3, Some("note.txt"), false).unwrap();
        // Exceed both the legacy history and the former 32-send outbox limit.
        let pending: Vec<_> = (0..33).map(|n| pending(n, vec![doc.clone()])).collect();
        storage
            .replace_scope(
                &scope,
                [],
                [],
                pending.iter().cloned().chain([sent("legacy")]),
            )
            .unwrap();
        let root = dir.path().join(format!("mobile-outbox-{A}"));
        let index = root.join("mobile-outbox-v1.json");
        let blob = fs::read_dir(root.join("mobile-outbox-blobs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        data["future"] = true.into();
        data["entries"][0]["future"] = 42.into();
        data["entries"][0]["send"]["outbox"]["prompt"]["future"] = 44.into();
        data["entries"][0]["blobs"][0]["future"] = 43.into();
        let bytes = serde_json::to_vec(&data).unwrap();
        fs::write(&index, &bytes).unwrap();
        let mut old: serde_json::Value =
            serde_json::from_slice(&fs::read(&storage.sends).unwrap()).unwrap();
        assert_eq!(old["sends"].as_array().unwrap().len(), 1);
        assert!(old["sends"][0]["send"].get("outbox").is_none());
        old["sends"][0]["send"]["unknown"] = true.into();
        old["sends"] = serde_json::Value::Array(vec![old["sends"][0].clone(); 12]);
        fs::write(&storage.sends, serde_json::to_vec(&old).unwrap()).unwrap();
        let legacy = UnconfirmedFile::load(&storage.sends, "one").unwrap();
        assert_eq!(legacy.for_scope(&scope).len(), 8);
        legacy.save(&storage.sends).unwrap();
        assert!(
            !fs::read_to_string(&storage.sends)
                .unwrap()
                .contains("unknown")
        );
        assert_eq!(fs::read(&index).unwrap(), bytes);
        assert_eq!(fs::read(blob).unwrap(), b"abc");
        let next = DraftStorage::open_in(dir.path(), A, "one").unwrap();
        assert_eq!(&next.restore(&scope).2[8..], pending);
        next.replace_scope(&scope, [], [], [pending[0].clone()])
            .unwrap();
        let after: serde_json::Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        assert_eq!(after["future"], true);
        assert_eq!(after["entries"][0], data["entries"][0]);
        DraftStorage::clear_pairing_in(dir.path(), A).unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn a_waiting_send_adds_nothing_to_the_drafts_an_earlier_release_reads() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        storage
            .replace_scope(&scope, [(None, "draft".into())], [], [sent("sent")])
            .unwrap();
        // Released builds refuse a draft file with any other key.
        let drafts: serde_json::Value =
            serde_json::from_slice(&fs::read(&storage.path).unwrap()).unwrap();
        let mut keys: Vec<_> = drafts.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["drafts", "identity", "next", "version"]);
        assert_eq!(storage.restore(&scope).2, [sent("sent")]);

        // Another credential under the same reference finds no message, and
        // forgetting the pairing or resetting leaves none behind.
        DraftStorage::open_in(dir.path(), A, "identity-b").unwrap();
        assert!(!storage.sends.exists());
        for clear in [
            (|dir| DraftStorage::clear_pairing_in(dir, A)) as fn(&Path) -> io::Result<()>,
            DraftStorage::reset_all_in,
        ] {
            storage
                .replace_scope(&scope, [], [], [sent("sent")])
                .unwrap();
            assert!(storage.sends.exists());
            clear(dir.path()).unwrap();
            assert!(!storage.sends.exists());
        }
    }

    #[test]
    fn a_message_recorded_twice_by_a_crash_comes_back_once() {
        let dir = tempfile::tempdir().unwrap();
        let scope = scope("/p");
        let storage = DraftStorage::open_in(dir.path(), A, "identity-a").unwrap();
        let drafts = || {
            [
                (Some("t1".to_owned()), "sent".to_owned()),
                (None, "sent".to_owned()),
            ]
        };
        // Both files hold it, as they do between the two writes of a send.
        storage
            .replace_scope(&scope, drafts(), [], [sent("sent")])
            .unwrap();
        let (drafts, _, sends) = storage.restore(&scope);
        assert_eq!(sends, [sent("sent")]);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].thread(), None, "another composer keeps its text");
    }
}
