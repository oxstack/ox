//! Bounded, text-only conversation composer drafts that survive an app relaunch.
//!
//! The caller owns the file path and the platform protection around it. This
//! module keeps the format, the pairing identity check, the exact scope and
//! thread keys, and the bounds. It never stores attachments, questions,
//! terminal input or anything except text typed in a conversation composer.

use crate::host_protocol::Scope;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read as _},
    path::Path,
};

pub const VERSION: u32 = 1;
/// The most drafts kept across every project and route on this phone.
pub const MAX_DRAFTS: usize = 32;
/// A longer composer is not persisted rather than truncated into different text.
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
/// The on-disk JSON is trimmed to this size before it is written.
pub const MAX_FILE_BYTES: usize = 512 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    identity: String,
    next: u64,
    drafts: Vec<Entry>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    scope: Scope,
    thread: Option<String>,
    text: String,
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

/// The drafts belonging to one paired credential.
pub struct DraftFile {
    identity: String,
    next: u64,
    drafts: Vec<Entry>,
}

impl DraftFile {
    pub fn empty(identity: impl Into<String>) -> Self {
        Self {
            identity: identity.into(),
            next: 0,
            drafts: vec![],
        }
    }

    /// Read drafts for this pairing. A missing, oversized, malformed or
    /// foreign file is treated as empty: a new pairing never sees another
    /// pairing's text.
    pub fn load(path: &Path, identity: &str) -> io::Result<Self> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::empty(identity));
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Ok(Self::empty(identity));
        }
        let Ok(saved) = serde_json::from_slice::<Saved>(&bytes) else {
            return Ok(Self::empty(identity));
        };
        if saved.version != VERSION || saved.identity != identity {
            return Ok(Self::empty(identity));
        }
        let mut file = Self {
            identity: identity.to_owned(),
            next: saved.next,
            drafts: saved.drafts,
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

    pub fn is_empty(&self) -> bool {
        self.drafts.is_empty()
    }

    pub fn len(&self) -> usize {
        self.drafts.len()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut drafts = self.drafts.clone();
        loop {
            let saved = Saved {
                version: VERSION,
                identity: self.identity.clone(),
                next: self.next,
                drafts: drafts.clone(),
            };
            let bytes = serde_json::to_vec(&saved)?;
            if bytes.len() <= MAX_FILE_BYTES {
                return crate::state_file::write_json(path, &saved);
            }
            let Some((oldest, _)) = drafts
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.updated)
            else {
                return Err(io::Error::other(
                    "The composer drafts are too large to save.",
                ));
            };
            drafts.remove(oldest);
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
        self.next = drafts
            .iter()
            .map(|entry| entry.updated)
            .max()
            .unwrap_or(self.next)
            .max(self.next);
        self.drafts = drafts;
    }
}

pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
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
}
