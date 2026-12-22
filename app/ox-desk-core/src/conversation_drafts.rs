//! Bounded, text-only conversation composer drafts that survive an app relaunch.
//!
//! The caller owns the file path and the platform protection around it. This
//! module keeps the format, the pairing identity check, the exact scope and
//! thread keys, and the bounds. It never stores attachments, questions,
//! terminal input or anything except text typed in a conversation composer and
//! the identities of host draft restores already put in one, so the same
//! restore is not applied twice across a relaunch.

use crate::{host_protocol::Scope, store::replica::UnconfirmedSend};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read as _},
    path::Path,
};

pub const VERSION: u32 = 1;
/// The most drafts kept across every project and route on this phone.
pub const MAX_DRAFTS: usize = 64;
/// The most sends without an answer kept for this pairing.
pub const MAX_UNCONFIRMED: usize = 8;
/// The most host restore identities remembered for this pairing.
pub const MAX_RESTORES: usize = 32;
/// A longer composer is not persisted rather than truncated into different text.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// A host identity is a session message id or a generation stamp. Anything
/// longer is not one, so it is dropped rather than remembered forever.
pub const MAX_MARKER_BYTES: usize = 256;
/// The on-disk JSON is trimmed to this size before it is written.
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    identity: String,
    next: u64,
    drafts: Vec<Entry>,
    /// Added after the first draft file shipped. It is absent from older files
    /// and empty here, so those files still load unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    restored: Vec<Restored>,
    /// Sends the host has not confirmed. The field is left out while there are
    /// none, so an older build still reads the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unconfirmed: Vec<Unconfirmed>,
}

/// One send that left the composer and has no answer yet. It is not a draft:
/// the host may have it, so it comes back with a warning.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Unconfirmed {
    scope: Scope,
    send: UnconfirmedSend,
    updated: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    scope: Scope,
    thread: Option<String>,
    text: String,
    updated: u64,
}

/// One host draft restore this pairing already put in a composer. The host
/// sends the same message identity again in every later snapshot, so a
/// relaunch has to know it was already reviewed even when the composer text
/// the user chose is gone.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Restored {
    scope: Scope,
    thread: String,
    message: String,
    updated: u64,
}

/// One restored composer text. A `None` thread is the new-conversation composer
/// on that exact project and runtime route.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedDraft {
    scope: Scope,
    thread: Option<String>,
    text: String,
}

impl SavedDraft {
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// One restore identity that was already applied for a thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedRestore {
    scope: Scope,
    thread: String,
    message: String,
}

impl SavedRestore {
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn thread(&self) -> &str {
        &self.thread
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The drafts belonging to one paired credential.
pub struct DraftFile {
    identity: String,
    next: u64,
    drafts: Vec<Entry>,
    restored: Vec<Restored>,
    unconfirmed: Vec<Unconfirmed>,
}

impl DraftFile {
    pub fn empty(identity: impl Into<String>) -> Self {
        Self {
            identity: identity.into(),
            next: 0,
            drafts: vec![],
            restored: vec![],
            unconfirmed: vec![],
        }
    }

    /// Read drafts for this pairing. A missing, oversized, malformed or
    /// foreign file is treated as empty: a new pairing never sees another
    /// pairing's text.
    pub fn load(path: &Path, identity: &str) -> io::Result<Self> {
        let Some(saved) = read_saved(path)? else {
            return Ok(Self::empty(identity));
        };
        if saved.version != VERSION || saved.identity != identity {
            return Ok(Self::empty(identity));
        }
        let mut file = Self {
            identity: identity.to_owned(),
            next: saved.next,
            drafts: saved.drafts,
            restored: saved.restored,
            unconfirmed: saved.unconfirmed,
        };
        file.sanitize();
        Ok(file)
    }

    /// Replace every saved draft for `scope` with the composer's current text.
    /// An empty set is an intentional clear and removes the old entries.
    pub fn replace_scope(
        &mut self,
        scope: &Scope,
        drafts: impl IntoIterator<Item = (Option<String>, String)>,
    ) {
        self.drafts.retain(|entry| &entry.scope != scope);
        for (thread, text) in drafts {
            self.next = self.next.saturating_add(1);
            self.drafts.push(Entry {
                scope: scope.clone(),
                thread,
                text,
                updated: self.next,
            });
        }
        self.sanitize();
    }

    /// Replace the restore identities already applied for `scope`. The markers
    /// are kept outside the text entries, so editing, clearing or sending a
    /// draft leaves them in place.
    pub fn replace_restored(
        &mut self,
        scope: &Scope,
        restored: impl IntoIterator<Item = (String, String)>,
    ) {
        let previous = std::mem::take(&mut self.restored);
        let mut others = Vec::with_capacity(previous.len());
        let mut same = Vec::new();
        for entry in previous {
            if &entry.scope == scope {
                same.push(entry);
            } else {
                others.push(entry);
            }
        }
        for (thread, message) in restored {
            if !marker_is_valid(&thread, &message) {
                continue;
            }
            match same.iter().position(|entry| entry.thread == thread) {
                Some(position) => {
                    let mut entry = same.remove(position);
                    if entry.message != message {
                        self.next = self.next.saturating_add(1);
                        entry.message = message;
                        entry.updated = self.next;
                    }
                    others.push(entry);
                }
                None => {
                    self.next = self.next.saturating_add(1);
                    others.push(Restored {
                        scope: scope.clone(),
                        thread,
                        message,
                        updated: self.next,
                    });
                }
            }
        }
        self.restored = others;
        self.sanitize();
    }

    /// Replace the unconfirmed sends of `scope`.
    pub fn replace_unconfirmed(
        &mut self,
        scope: &Scope,
        sends: impl IntoIterator<Item = UnconfirmedSend>,
    ) {
        self.unconfirmed.retain(|entry| &entry.scope != scope);
        for send in sends {
            self.next = self.next.saturating_add(1);
            self.unconfirmed.push(Unconfirmed {
                scope: scope.clone(),
                send,
                updated: self.next,
            });
        }
        self.sanitize();
    }

    pub fn unconfirmed_for_scope(&self, scope: &Scope) -> Vec<UnconfirmedSend> {
        self.unconfirmed
            .iter()
            .filter(|entry| &entry.scope == scope)
            .map(|entry| entry.send.clone())
            .collect()
    }

    /// Clear one composer, leaving every other draft in the file.
    pub fn remove(&mut self, scope: &Scope, thread: Option<&str>) {
        self.drafts
            .retain(|entry| !(&entry.scope == scope && entry.thread.as_deref() == thread));
    }

    pub fn for_scope<'a>(&'a self, scope: &'a Scope) -> impl Iterator<Item = SavedDraft> + 'a {
        self.drafts
            .iter()
            .filter(move |entry| &entry.scope == scope)
            .map(|entry| SavedDraft {
                scope: entry.scope.clone(),
                thread: entry.thread.clone(),
                text: entry.text.clone(),
            })
    }

    pub fn restored_for_scope<'a>(
        &'a self,
        scope: &'a Scope,
    ) -> impl Iterator<Item = SavedRestore> + 'a {
        self.restored
            .iter()
            .filter(move |entry| &entry.scope == scope)
            .map(|entry| SavedRestore {
                scope: entry.scope.clone(),
                thread: entry.thread.clone(),
                message: entry.message.clone(),
            })
    }

    pub fn is_empty(&self) -> bool {
        self.drafts.is_empty() && self.restored.is_empty() && self.unconfirmed.is_empty()
    }

    pub fn len(&self) -> usize {
        self.drafts.len()
    }

    pub fn restored_len(&self) -> usize {
        self.restored.len()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut drafts = self.drafts.clone();
        let mut restored = self.restored.clone();
        loop {
            let saved = Saved {
                version: VERSION,
                identity: self.identity.clone(),
                next: self.next,
                drafts: drafts.clone(),
                restored: restored.clone(),
                // Few enough to fit even when every byte is escaped.
                unconfirmed: self.unconfirmed.clone(),
            };
            let bytes = serde_json::to_vec(&saved)?;
            if bytes.len() <= MAX_FILE_BYTES {
                return crate::state_file::write_bytes(path, &bytes);
            }
            let oldest_draft = drafts
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.updated)
                .map(|(index, entry)| (index, entry.updated));
            let oldest_restored = restored
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.updated)
                .map(|(index, entry)| (index, entry.updated));
            match (oldest_draft, oldest_restored) {
                (Some((draft, draft_updated)), Some((marker, marker_updated))) => {
                    if marker_updated < draft_updated {
                        restored.remove(marker);
                    } else {
                        drafts.remove(draft);
                    }
                }
                (Some((draft, _)), None) => {
                    drafts.remove(draft);
                }
                (None, Some((marker, _))) => {
                    restored.remove(marker);
                }
                (None, None) => {
                    return Err(io::Error::other(
                        "The composer drafts are too large to save.",
                    ));
                }
            }
        }
    }

    fn sanitize(&mut self) {
        let mut newest: HashMap<(Scope, Option<String>), Entry> = HashMap::new();
        for entry in std::mem::take(&mut self.drafts) {
            if entry.text.trim().is_empty() || entry.text.len() > MAX_TEXT_BYTES {
                continue;
            }
            let key = (entry.scope.clone(), entry.thread.clone());
            match newest.get(&key) {
                Some(current) if current.updated >= entry.updated => {}
                _ => {
                    newest.insert(key, entry);
                }
            }
        }
        let mut drafts: Vec<_> = newest.into_values().collect();
        drafts.sort_by_key(|entry| entry.updated);
        if drafts.len() > MAX_DRAFTS {
            drafts.drain(..drafts.len() - MAX_DRAFTS);
        }

        let mut newest: HashMap<(Scope, String), Restored> = HashMap::new();
        for entry in std::mem::take(&mut self.restored) {
            if !marker_is_valid(&entry.thread, &entry.message) {
                continue;
            }
            let key = (entry.scope.clone(), entry.thread.clone());
            match newest.get(&key) {
                Some(current) if current.updated >= entry.updated => {}
                _ => {
                    newest.insert(key, entry);
                }
            }
        }
        let mut restored: Vec<_> = newest.into_values().collect();
        restored.sort_by_key(|entry| entry.updated);
        if restored.len() > MAX_RESTORES {
            restored.drain(..restored.len() - MAX_RESTORES);
        }

        self.unconfirmed.retain(|entry| {
            entry.send.text.len() <= MAX_TEXT_BYTES
                && (!entry.send.text.trim().is_empty() || entry.send.attachments > 0)
        });
        self.unconfirmed.sort_by_key(|entry| entry.updated);
        let extra = self.unconfirmed.len().saturating_sub(MAX_UNCONFIRMED);
        self.unconfirmed.drain(..extra);

        self.next = drafts
            .iter()
            .map(|entry| entry.updated)
            .chain(restored.iter().map(|entry| entry.updated))
            .chain(self.unconfirmed.iter().map(|entry| entry.updated))
            .max()
            .unwrap_or(self.next)
            .max(self.next);
        self.drafts = drafts;
        self.restored = restored;
    }
}

fn marker_is_valid(thread: &str, message: &str) -> bool {
    !thread.is_empty() && !message.is_empty() && message.len() <= MAX_MARKER_BYTES
}

/// The bounded read shared by `load`, the identity check and the
/// identity-checked removal. A missing, oversized or malformed file reads as
/// `None`, exactly as `load` treats it, so no caller can act on bytes it did
/// not fully parse.
fn read_saved(path: &Path) -> io::Result<Option<Saved>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Ok(None);
    }
    Ok(serde_json::from_slice::<Saved>(&bytes).ok())
}

/// The pairing identity recorded in a readable draft file, even when it holds
/// no drafts. Missing, oversized, malformed and unknown-version files have
/// none.
///
/// This lets a caller move the single file an older build wrote to that
/// credential's own file, and only for the credential that wrote it.
pub fn stored_identity(path: &Path) -> io::Result<Option<String>> {
    Ok(read_saved(path)?
        .filter(|saved| saved.version == VERSION)
        .map(|saved| saved.identity))
}

pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Remove the draft file only when it records exactly `identity`.
///
/// A missing, oversized, malformed or foreign file is left untouched: the
/// caller may only discard text it can prove belongs to the pairing it is
/// removing. Returns whether a file was removed.
pub fn remove_if_identity(path: &Path, identity: &str) -> io::Result<bool> {
    let Some(saved) = read_saved(path)? else {
        return Ok(false);
    };
    if saved.version != VERSION || saved.identity != identity {
        return Ok(false);
    }
    remove(path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Billing, Route, Runtime};
    use std::path::PathBuf;

    fn scope(project: &str, runtime: Runtime, alias: Option<&str>) -> Scope {
        Scope {
            project: PathBuf::from(project),
            route: Route {
                runtime,
                billing: alias.map_or(Billing::Subscription, |alias| Billing::Api(alias.into())),
            },
        }
    }

    fn save(path: &Path, identity: &str, drafts: &[(Scope, Option<&str>, &str)]) -> DraftFile {
        let mut file = DraftFile::empty(identity);
        for (scope, thread, text) in drafts {
            file.replace_scope(scope, [((*thread).map(str::to_owned), (*text).to_owned())]);
        }
        file.save(path).unwrap();
        file
    }

    #[test]
    fn another_pairing_never_sees_these_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let scope = scope("/p", Runtime::Codex, None);
        let file = save(&path, "pairing-a", &[(scope.clone(), None, "only for A")]);
        assert_eq!(file.for_scope(&scope).count(), 1);

        let wrong = DraftFile::load(&path, "pairing-b").unwrap();
        assert!(wrong.is_empty());
        assert_eq!(wrong.for_scope(&scope).count(), 0);

        let right = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(
            right.for_scope(&scope).map(|d| d.text).collect::<Vec<_>>(),
            ["only for A"]
        );
    }

    #[test]
    fn unconfirmed_sends_are_kept_apart_from_drafts_and_leave_no_trace_once_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let a = scope("/a", Runtime::Codex, None);
        let b = scope("/b", Runtime::Codex, None);
        let send = |text: &str| UnconfirmedSend {
            thread: Some("t1".into()),
            text: text.into(),
            attachments: 0,
            seen: 1,
            after: None,
        };
        let mut file = DraftFile::empty("pairing-a");
        file.replace_scope(&a, [(Some("t1".into()), "follow-up".into())]);
        file.replace_unconfirmed(&a, [send("sent on a")]);
        file.replace_unconfirmed(&b, [send("sent on b")]);
        file.save(&path).unwrap();

        let mut loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(loaded.unconfirmed_for_scope(&a), [send("sent on a")]);
        assert_eq!(loaded.for_scope(&a).count(), 1);
        // Desktop and older phones replace only the drafts of a scope.
        loaded.replace_scope(&a, []);
        assert_eq!(loaded.unconfirmed_for_scope(&a).len(), 1);
        loaded.replace_unconfirmed(&a, []);
        assert!(loaded.unconfirmed_for_scope(&a).is_empty());
        loaded.replace_unconfirmed(&b, []);
        loaded.save(&path).unwrap();
        // A build from before the field refuses unknown ones.
        assert!(!fs::read_to_string(&path).unwrap().contains("unconfirmed"));
    }

    #[test]
    fn project_route_and_thread_are_exact_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let a = scope("/a", Runtime::Codex, None);
        let b = scope("/b", Runtime::Codex, None);
        let api = scope("/a", Runtime::Codex, Some("openrouter/ox"));

        let mut file = DraftFile::empty("pairing-a");
        file.replace_scope(&a, [(None, "new on a".into())]);
        file.replace_scope(&a, [(Some("t1".into()), "thread one".into())]);
        file.replace_scope(&b, [(None, "new on b".into())]);
        file.replace_scope(&api, [(Some("t1".into()), "api thread".into())]);
        file.save(&path).unwrap();

        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(
            loaded.for_scope(&a).map(|d| d.text).collect::<Vec<_>>(),
            ["thread one"]
        );
        assert_eq!(
            loaded.for_scope(&b).map(|d| d.text).collect::<Vec<_>>(),
            ["new on b"]
        );
        assert_eq!(
            loaded.for_scope(&api).map(|d| d.text).collect::<Vec<_>>(),
            ["api thread"]
        );
    }

    #[test]
    fn an_empty_replacement_clears_a_scope_and_removal_clears_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let a = scope("/a", Runtime::Claude, None);
        let b = scope("/b", Runtime::Claude, None);
        let mut file = DraftFile::empty("pairing-a");
        file.replace_scope(&a, [(None, "clear me".into())]);
        file.replace_scope(&b, [(None, "keep me".into())]);
        file.save(&path).unwrap();

        file.replace_scope(&a, []);
        file.save(&path).unwrap();
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(loaded.for_scope(&a).count(), 0);
        assert_eq!(
            loaded.for_scope(&b).map(|d| d.text).collect::<Vec<_>>(),
            ["keep me"]
        );

        remove(&path).unwrap();
        assert!(DraftFile::load(&path, "pairing-a").unwrap().is_empty());
        remove(&path).unwrap();
    }

    #[test]
    fn only_the_recorded_identity_can_remove_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let scope = scope("/p", Runtime::Codex, None);
        save(&path, "pairing-a", &[(scope.clone(), None, "kept")]);

        // A different pairing, a malformed file and a missing file are each
        // left alone rather than deleted on a guess.
        assert!(!remove_if_identity(&path, "pairing-b").unwrap());
        assert_eq!(
            DraftFile::load(&path, "pairing-a")
                .unwrap()
                .for_scope(&scope)
                .map(|draft| draft.text)
                .collect::<Vec<_>>(),
            ["kept"]
        );

        fs::write(&path, b"not a draft file").unwrap();
        assert!(!remove_if_identity(&path, "pairing-a").unwrap());
        assert!(path.exists());

        fs::remove_file(&path).unwrap();
        assert!(!remove_if_identity(&path, "pairing-a").unwrap());

        save(&path, "pairing-a", &[(scope, None, "kept")]);
        assert!(remove_if_identity(&path, "pairing-a").unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn drafts_are_bounded_and_oversized_text_is_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let mut file = DraftFile::empty("pairing-a");
        for index in 0..(MAX_DRAFTS + 8) {
            let scope = scope(&format!("/p{index}"), Runtime::Codex, None);
            file.replace_scope(&scope, [(None, "x".repeat(1024))]);
        }
        let huge = scope("/huge", Runtime::Codex, None);
        file.replace_scope(&huge, [(None, "x".repeat(MAX_TEXT_BYTES + 1))]);
        file.save(&path).unwrap();

        assert!(fs::metadata(&path).unwrap().len() as usize <= MAX_FILE_BYTES);
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        let count = (0..(MAX_DRAFTS + 8))
            .filter(|index| {
                loaded
                    .for_scope(&scope(&format!("/p{index}"), Runtime::Codex, None))
                    .next()
                    .is_some()
            })
            .count();
        assert_eq!(count, MAX_DRAFTS);
        assert!(loaded.for_scope(&huge).next().is_none());
    }

    #[test]
    fn the_file_limit_writes_a_bounded_older_draft_subset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let mut file = DraftFile::empty("pairing-a");
        // JSON escaping inflates these control characters sixfold, so even
        // MAX_DRAFTS entries exceed the file budget.
        for index in 0..MAX_DRAFTS {
            let scope = scope(&format!("/p{index}"), Runtime::Codex, None);
            file.replace_scope(&scope, [(None, "\u{1}".repeat(MAX_TEXT_BYTES))]);
        }
        file.save(&path).unwrap();
        assert!(fs::metadata(&path).unwrap().len() as usize <= MAX_FILE_BYTES);
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert!(loaded.len() < MAX_DRAFTS);
        assert!(!loaded.is_empty());
    }

    #[test]
    fn one_submitted_composer_is_removed_before_its_send_is_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let scope = scope("/p", Runtime::Codex, None);
        let mut file = DraftFile::empty("pairing-a");
        file.replace_scope(
            &scope,
            [
                (None, "new conversation".into()),
                (Some("t00000".into()), "being sent".into()),
            ],
        );
        file.save(&path).unwrap();

        file.remove(&scope, Some("t00000"));
        file.save(&path).unwrap();
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(
            loaded
                .for_scope(&scope)
                .map(|draft| draft.thread)
                .collect::<Vec<_>>(),
            [None]
        );

        file.remove(&scope, None);
        file.save(&path).unwrap();
        assert!(DraftFile::load(&path, "pairing-a").unwrap().is_empty());
    }

    #[test]
    fn an_oversized_file_is_ignored_after_a_bounded_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        fs::write(&path, vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        assert!(DraftFile::load(&path, "pairing-a").unwrap().is_empty());
    }

    fn markers(file: &DraftFile, scope: &Scope) -> Vec<(String, String)> {
        file.restored_for_scope(scope)
            .map(|entry| (entry.thread().to_owned(), entry.message().to_owned()))
            .collect()
    }

    #[test]
    fn a_reviewed_restore_marker_outlives_the_text_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let scope = scope("/p", Runtime::Codex, None);
        let mut file = DraftFile::empty("pairing-a");
        file.replace_restored(&scope, [("t00000".into(), "restore-1".into())]);
        file.replace_scope(&scope, [(Some("t00000".into()), "edited by hand".into())]);
        file.save(&path).unwrap();

        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(
            loaded.for_scope(&scope).map(|d| d.text).collect::<Vec<_>>(),
            ["edited by hand"]
        );
        assert_eq!(
            markers(&loaded, &scope),
            [("t00000".into(), "restore-1".into())]
        );

        // A deliberate clear removes the text and keeps the marker.
        let mut file = loaded;
        file.replace_scope(&scope, []);
        file.save(&path).unwrap();
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(loaded.for_scope(&scope).count(), 0);
        assert_eq!(
            markers(&loaded, &scope),
            [("t00000".into(), "restore-1".into())]
        );

        // A send removes only its own composer entry.
        let mut file = loaded;
        file.replace_scope(&scope, [(Some("t00000".into()), "being sent".into())]);
        file.remove(&scope, Some("t00000"));
        file.save(&path).unwrap();
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(loaded.for_scope(&scope).count(), 0);
        assert_eq!(
            markers(&loaded, &scope),
            [("t00000".into(), "restore-1".into())]
        );
    }

    #[test]
    fn restore_markers_are_keyed_by_pairing_scope_and_thread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let a = scope("/a", Runtime::Codex, None);
        let b = scope("/b", Runtime::Codex, None);
        let mut file = DraftFile::empty("pairing-a");
        file.replace_restored(&a, [("t1".into(), "on a".into())]);
        file.replace_restored(&b, [("t1".into(), "on b".into())]);
        file.save(&path).unwrap();

        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(markers(&loaded, &a), [("t1".into(), "on a".into())]);
        assert_eq!(markers(&loaded, &b), [("t1".into(), "on b".into())]);

        let other = DraftFile::load(&path, "pairing-b").unwrap();
        assert!(other.is_empty());
        assert_eq!(markers(&other, &a).len(), 0);

        // A new identity replaces the old one for that thread only.
        let mut file = loaded;
        file.replace_restored(&a, [("t1".into(), "on a again".into())]);
        file.save(&path).unwrap();
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(markers(&loaded, &a), [("t1".into(), "on a again".into())]);
        assert_eq!(markers(&loaded, &b), [("t1".into(), "on b".into())]);
    }

    #[test]
    fn restore_markers_are_bounded_and_invalid_ones_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let mut file = DraftFile::empty("pairing-a");
        for index in 0..(MAX_RESTORES + 8) {
            let scope = scope(&format!("/p{index}"), Runtime::Codex, None);
            file.replace_restored(&scope, [("t1".into(), format!("restore-{index}"))]);
        }
        let long = scope("/long", Runtime::Codex, None);
        file.replace_restored(&long, [("t1".into(), "x".repeat(MAX_MARKER_BYTES + 1))]);
        file.save(&path).unwrap();

        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(loaded.restored_len(), MAX_RESTORES);
        assert_eq!(
            markers(&loaded, &scope("/p0", Runtime::Codex, None)).len(),
            0,
            "the oldest marker is the one dropped"
        );
        assert_eq!(markers(&loaded, &long).len(), 0);
        assert_eq!(
            markers(
                &loaded,
                &scope(&format!("/p{}", MAX_RESTORES + 7), Runtime::Codex, None)
            ),
            [("t1".into(), format!("restore-{}", MAX_RESTORES + 7))]
        );
    }

    #[test]
    fn a_draft_file_without_restore_markers_keeps_the_old_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        let scope = scope("/p", Runtime::Codex, None);
        save(&path, "pairing-a", &[(scope.clone(), None, "typed")]);

        // No marker was ever applied, so the extra key is not written and an
        // older build reads the file as it always did.
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("restored"));
        let loaded = DraftFile::load(&path, "pairing-a").unwrap();
        assert_eq!(
            loaded.for_scope(&scope).map(|d| d.text).collect::<Vec<_>>(),
            ["typed"]
        );
        assert_eq!(loaded.restored_len(), 0);
    }

    #[test]
    fn stored_identity_reads_the_envelope_without_exposing_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drafts.json");
        assert_eq!(stored_identity(&path).unwrap(), None);

        let scope = scope("/p", Runtime::Codex, None);
        save(&path, "pairing-a", &[(scope, None, "typed")]);
        assert_eq!(
            stored_identity(&path).unwrap().as_deref(),
            Some("pairing-a")
        );

        // An empty file still names its pairing: adoption must not depend on
        // there being text left.
        let empty = dir.path().join("empty.json");
        DraftFile::empty("pairing-a").save(&empty).unwrap();
        assert_eq!(
            stored_identity(&empty).unwrap().as_deref(),
            Some("pairing-a")
        );

        let malformed = dir.path().join("malformed.json");
        fs::write(&malformed, b"{").unwrap();
        assert_eq!(stored_identity(&malformed).unwrap(), None);
    }
}
