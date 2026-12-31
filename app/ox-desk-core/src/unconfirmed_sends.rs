//! Messages that left a composer and have no answer from the host yet, kept
//! across an app relaunch.
//!
//! They are not drafts: the host may have them, so they come back with a
//! warning. They have a file of their own because earlier releases refuse a
//! whole draft file that holds a field they do not know. After going back to
//! such a release, the drafts are still there and this file is left alone.
//!
//! The caller owns the path and the platform protection around it.

use crate::{
    conversation_drafts::MAX_TEXT_BYTES, host_protocol::Scope, store::replica::UnconfirmedSend,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read as _},
    path::Path,
};

const VERSION: u32 = 1;
/// The most sends without an answer kept for one pairing.
pub const MAX_SENDS: usize = 8;
/// Room for the most sends even when every byte of their text is escaped.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    identity: String,
    sends: Vec<Entry>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Entry {
    scope: Scope,
    send: UnconfirmedSend,
}

/// The unconfirmed sends of one paired credential, oldest first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnconfirmedFile {
    identity: String,
    sends: Vec<Entry>,
}

impl UnconfirmedFile {
    /// Read the sends of this pairing. A missing, oversized, malformed or
    /// foreign file is empty.
    pub fn load(path: &Path, identity: &str) -> io::Result<Self> {
        let sends = read(path)?
            .filter(|saved| saved.identity == identity)
            .map(|saved| saved.sends)
            .unwrap_or_default();
        let mut file = Self {
            identity: identity.to_owned(),
            sends,
        };
        file.bound();
        Ok(file)
    }

    pub fn replace_scope(
        &mut self,
        scope: &Scope,
        sends: impl IntoIterator<Item = UnconfirmedSend>,
    ) {
        self.sends.retain(|entry| &entry.scope != scope);
        self.sends.extend(sends.into_iter().map(|send| Entry {
            scope: scope.clone(),
            send,
        }));
        self.bound();
    }

    pub fn for_scope(&self, scope: &Scope) -> Vec<UnconfirmedSend> {
        self.sends
            .iter()
            .filter(|entry| &entry.scope == scope)
            .map(|entry| entry.send.clone())
            .collect()
    }

    /// Write the file, or remove it when nothing waits for an answer.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.sends.is_empty() {
            return crate::conversation_drafts::remove(path);
        }
        crate::state_file::write_json(
            path,
            &Saved {
                version: VERSION,
                identity: self.identity.clone(),
                sends: self.sends.clone(),
            },
        )
    }

    fn bound(&mut self) {
        self.sends.retain(|Entry { send, .. }| {
            send.outbox.is_none()
                && send.text.len() <= MAX_TEXT_BYTES
                && (!send.text.trim().is_empty() || send.attachments > 0)
        });
        let extra = self.sends.len().saturating_sub(MAX_SENDS);
        self.sends.drain(..extra);
    }
}

/// Remove the file unless it belongs to `identity`: a credential paired later
/// under the same reference must not find another one's messages. A read that
/// fails leaves the file in place.
pub fn remove_unless_identity(path: &Path, identity: &str) -> io::Result<()> {
    match read(path)? {
        Some(saved) if saved.identity == identity => Ok(()),
        _ => crate::conversation_drafts::remove(path),
    }
}

fn read(path: &Path) -> io::Result<Option<Saved>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(None);
    }
    Ok(serde_json::from_slice::<Saved>(&bytes)
        .ok()
        .filter(|saved| saved.version == VERSION))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Route;

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn send(text: &str) -> UnconfirmedSend {
        UnconfirmedSend {
            outbox: None,
            thread: None,
            text: text.into(),
            attachments: 0,
            seen: 0,
            after: None,
        }
    }

    #[test]
    fn durable_payloads_never_enter_the_legacy_file_or_displace_its_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sends");
        let s = scope("/a");
        let mut file = UnconfirmedFile::load(&path, "one").unwrap();
        let mut item = send("pending");
        item.outbox = Some(crate::store::replica::Outbox {
            rejection: None,
            request: "outbox-a".into(),
            prompt: Default::default(),
        });
        file.replace_scope(
            &s,
            [send("legacy")].into_iter().chain(vec![item; MAX_SENDS]),
        );
        file.save(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("outbox"));
        assert_eq!(
            UnconfirmedFile::load(&path, "one").unwrap().for_scope(&s),
            [send("legacy")]
        );
    }

    #[test]
    fn sends_are_kept_per_scope_and_credential_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sends.json");
        let (a, b) = (scope("/a"), scope("/b"));
        let mut file = UnconfirmedFile::load(&path, "one").unwrap();
        file.replace_scope(&a, [send("kept")]);
        file.replace_scope(&b, [send("other"), send(" ")]);
        file.save(&path).unwrap();
        let mut file = UnconfirmedFile::load(&path, "one").unwrap();
        assert_eq!(file.for_scope(&a), [send("kept")]);
        assert_eq!(file.for_scope(&b), [send("other")]);
        assert!(
            UnconfirmedFile::load(&path, "two")
                .unwrap()
                .for_scope(&a)
                .is_empty()
        );

        // The largest file it can write is one it reads back.
        let long = |n: u8| send(&format!("{n}{}", "\u{1}".repeat(MAX_TEXT_BYTES - 1)));
        file.replace_scope(&a, (0..9).map(long));
        file.save(&path).unwrap();
        let file = UnconfirmedFile::load(&path, "one").unwrap();
        assert_eq!(
            file.for_scope(&a),
            (1..9).map(long).collect::<Vec<_>>(),
            "the oldest leaves first"
        );
        assert!(file.for_scope(&b).is_empty());
    }

    #[test]
    fn a_file_with_nothing_waiting_or_of_another_credential_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sends.json");
        let a = scope("/a");
        let mut file = UnconfirmedFile::load(&path, "one").unwrap();
        file.replace_scope(&a, [send("kept")]);
        file.save(&path).unwrap();
        remove_unless_identity(&path, "one").unwrap();
        assert!(path.exists());
        remove_unless_identity(&path, "two").unwrap();
        assert!(!path.exists());
        file.save(&path).unwrap();
        file.replace_scope(&a, []);
        file.save(&path).unwrap();
        assert!(!path.exists());
        file.save(&path).unwrap();
    }
}
