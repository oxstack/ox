//! One directory per pairing. Legacy clients have no reason to open it.
//! A request ID (including the negotiated host epoch) names an immutable payload.
use super::{Scope, UnconfirmedSend, protect};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_desk_core::mentions::{ImageInput, MAX_UPLOAD_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tempfile::NamedTempFile;

pub(super) const PREFIX: &str = "mobile-outbox-";
const INDEX: &str = "mobile-outbox-v1.json";
const BLOBS: &str = "mobile-outbox-blobs";
type Extra = serde_json::Map<String, serde_json::Value>;

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    identity: String,
    entries: Vec<Entry>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    scope: Scope,
    // Keep the original JSON, including fields added by newer clients inside
    // prompts and context chips. Only decode when restoring this scope.
    send: serde_json::Value,
    blobs: Vec<Blob>,
    #[serde(flatten)]
    extra: Extra,
}

impl Entry {
    fn request(&self) -> Option<&str> {
        self.send["outbox"]["request"].as_str()
    }

    fn restore(self, dir: &Path) -> io::Result<UnconfirmedSend> {
        let mut send: UnconfirmedSend = serde_json::from_value(self.send)?;
        let outbox = send.outbox.as_mut().ok_or_else(invalid)?;
        let mut remaining = MAX_UPLOAD_BYTES;
        outbox.prompt.attachments = self
            .blobs
            .iter()
            .map(|b| b.restore(dir, &mut remaining))
            .collect::<io::Result<_>>()?;
        Ok(send)
    }
}

#[derive(Serialize, Deserialize)]
struct Blob {
    sha256: String,
    name: Option<String>,
    mime: Option<String>,
    #[serde(flatten)]
    extra: Extra,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Cannot recover the saved mobile outbox",
    )
}

fn payload(image: &ImageInput) -> io::Result<&Arc<str>> {
    match image {
        ImageInput::Document { data, .. } | ImageInput::Clipboard(_, data) => Ok(data),
        ImageInput::File(_) => Err(invalid()),
    }
}

struct Staged {
    source: Weak<str>,
    file: NamedTempFile,
    hash: String,
}

impl Staged {
    fn write(dir: &Path, image: &ImageInput) -> io::Result<Self> {
        let source = payload(image)?;
        let encoded = match image {
            ImageInput::Clipboard(mime, _) => source
                .strip_prefix(&format!("data:{mime};base64,"))
                .ok_or_else(invalid)?,
            _ => source,
        };
        fs::create_dir_all(dir)?;
        let mut file = tempfile::Builder::new()
            .prefix(".stage-")
            .tempfile_in(dir)?;
        protect(file.path())?;
        let mut hash = Sha256::new();
        // Decode in multiples of four without allocating a second full upload.
        let mut buf = vec![0; 48 * 1024];
        for chunk in encoded.as_bytes().chunks(64 * 1024) {
            let n = STANDARD
                .decode_slice(chunk, &mut buf)
                .map_err(|_| invalid())?;
            hash.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        file.as_file().sync_all()?;
        Ok(Self {
            source: Arc::downgrade(source),
            file,
            hash: format!("{:x}", hash.finalize()),
        })
    }
}

impl Blob {
    fn restore(&self, dir: &Path, remaining: &mut usize) -> io::Result<ImageInput> {
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let file = fs::File::open(dir.join(format!("{}.bin", self.sha256)))?;
        let size = usize::try_from(file.metadata()?.len()).map_err(|_| invalid())?;
        *remaining = remaining.checked_sub(size).ok_or_else(invalid)?;
        let mut data = match (&self.name, &self.mime) {
            (Some(_), None) => String::new(),
            (None, Some(mime)) => format!("data:{mime};base64,"),
            _ => return Err(invalid()),
        };
        data.reserve(size.div_ceil(3) * 4);
        let mut hash = Sha256::new();
        let mut buf = vec![0; 48 * 1024];
        let mut reader = file;
        let mut left = size;
        while left > 0 {
            let n = left.min(buf.len());
            reader.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            STANDARD.encode_string(&buf[..n], &mut data);
            left -= n;
        }
        if format!("{:x}", hash.finalize()) != self.sha256 {
            return Err(invalid());
        }
        Ok(match &self.name {
            Some(name) => ImageInput::Document {
                name: name.clone(),
                data: data.into(),
            },
            None => ImageInput::Clipboard(self.mime.clone().unwrap(), data.into()),
        })
    }
}

#[derive(Clone)]
pub(super) struct Storage {
    dir: PathBuf,
    identity: String,
    staged: Arc<Mutex<Vec<Staged>>>,
    // An absent request means ack/dismissal only if we previously handed it
    // to the replica or wrote it ourselves. A failed read is not an ack.
    known: Arc<Mutex<HashSet<String>>>,
}

impl Storage {
    pub(super) fn open(dir: PathBuf, identity: &str) -> Self {
        let storage = Self {
            dir,
            identity: identity.into(),
            staged: Default::default(),
            known: Default::default(),
        };
        if let Ok(index) = storage.read() {
            if index.identity != identity {
                let _ = fs::remove_dir_all(&storage.dir);
            } else {
                storage.collect(&index, true);
            }
        }
        storage
    }

    fn read(&self) -> io::Result<Index> {
        let bytes = match fs::read(self.dir.join(INDEX)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Index {
                    version: 1,
                    identity: self.identity.clone(),
                    entries: vec![],
                    extra: Extra::new(),
                });
            }
            other => other?,
        };
        let index: Index = serde_json::from_slice(&bytes)?;
        if index.version != 1 {
            return Err(invalid());
        }
        Ok(index)
    }

    pub(super) fn stage(&self, image: &ImageInput) -> io::Result<()> {
        let staged = Staged::write(&self.dir.join(BLOBS), image)?;
        let mut cache = self.staged.lock().unwrap();
        cache.retain(|s| s.source.strong_count() != 0);
        cache.push(staged);
        Ok(())
    }

    pub(super) fn unstage(&self, image: &ImageInput) {
        if let Ok(data) = payload(image) {
            let source = Arc::downgrade(data);
            self.staged
                .lock()
                .unwrap()
                .retain(|s| !s.source.ptr_eq(&source));
        }
    }

    fn store(&self, image: &ImageInput) -> io::Result<Blob> {
        let dir = self.dir.join(BLOBS);
        let source = Arc::downgrade(payload(image)?);
        let staged = {
            let mut cache = self.staged.lock().unwrap();
            cache
                .iter()
                .position(|s| s.source.ptr_eq(&source))
                .map(|i| cache.swap_remove(i))
        };
        let staged = match staged {
            Some(s) => s,
            None => Staged::write(&dir, image)?,
        };
        let path = dir.join(format!("{}.bin", staged.hash));
        if !path.try_exists()? {
            staged.file.persist(path)?;
            fs::File::open(&dir)?.sync_all()?;
        }
        let (name, mime) = match image {
            ImageInput::Document { name, .. } => (Some(name.clone()), None),
            ImageInput::Clipboard(mime, _) => (None, Some(mime.clone())),
            ImageInput::File(_) => return Err(invalid()),
        };
        Ok(Blob {
            sha256: staged.hash,
            name,
            mime,
            extra: Extra::new(),
        })
    }

    pub(super) fn restore(&self, scope: &Scope) -> io::Result<Vec<UnconfirmedSend>> {
        let index = self.read()?;
        if index.identity != self.identity {
            return Err(invalid());
        }
        let dir = self.dir.join(BLOBS);
        let restored: Vec<_> = index
            .entries
            .into_iter()
            .filter(|e| &e.scope == scope)
            .filter_map(|entry| entry.restore(&dir).ok())
            .collect();
        self.known.lock().unwrap().extend(
            restored
                .iter()
                .filter_map(|s| s.outbox.as_ref().map(|o| o.request.clone())),
        );
        Ok(restored)
    }

    // Publish additions before their drafts disappear. Retire sends only after
    // the replacement drafts are durable. Never collect against a failed write.
    pub(super) fn replace(
        &self,
        scope: &Scope,
        sends: &[UnconfirmedSend],
        save_drafts: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut index = self.read()?;
        if index.identity != self.identity {
            return Err(invalid());
        }
        let mut keep = HashSet::new();
        // Keep the immutable prompt, blobs and unknown fields when only the
        // receipt changes for an existing request.
        let mut updated = false;
        let existing: HashMap<_, _> = index
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| &e.scope == scope)
            .filter_map(|(i, e)| Some((e.request()?.to_owned(), i)))
            .collect();
        let mut additions = Vec::new();
        for send in sends {
            let Some(outbox) = &send.outbox else { continue };
            let id = outbox.request.as_str();
            if !keep.insert(id) {
                continue;
            }
            if let Some(&i) = existing.get(id) {
                if let Some(error) = outbox.rejection.as_deref()
                    && index.entries[i].send["outbox"]["rejection"].as_str() != Some(error)
                {
                    index.entries[i].send["outbox"]["rejection"] = error.into();
                    updated = true;
                }
                continue;
            }
            let mut send = send.clone();
            let images = std::mem::take(&mut send.outbox.as_mut().unwrap().prompt.attachments);
            let blobs = images
                .iter()
                .map(|image| self.store(image))
                .collect::<io::Result<_>>()
                .inspect_err(|_| self.collect(&index, false))?;
            additions.push(Entry {
                scope: scope.clone(),
                send: serde_json::to_value(send)?,
                blobs,
                extra: Extra::new(),
            });
        }
        if updated || !additions.is_empty() {
            let before = index.entries.len();
            index.entries.extend(additions);
            if let Err(error) = self.write(&index) {
                index.entries.truncate(before);
                self.collect(&index, false);
                return Err(error);
            }
        }
        let mut known = self.known.lock().unwrap();
        known.extend(keep.iter().map(|id| id.to_string()));
        save_drafts()?;
        let written = index.entries.len();
        index.entries.retain(|e| {
            &e.scope != scope
                || e.request()
                    .is_none_or(|id| !known.contains(id) || keep.contains(id))
        });
        if written != index.entries.len() {
            self.write(&index)?;
            self.collect(&index, false);
            let remaining: HashSet<_> = index.entries.iter().filter_map(Entry::request).collect();
            known.retain(|id| remaining.contains(id.as_str()));
        }
        Ok(())
    }

    fn write(&self, index: &Index) -> io::Result<()> {
        let path = self.dir.join(INDEX);
        if index.entries.is_empty() && index.extra.is_empty() {
            return ox_desk_core::conversation_drafts::remove(&path);
        }
        fs::create_dir_all(&self.dir)?;
        let mut tmp = NamedTempFile::new_in(&self.dir)?;
        protect(tmp.path())?;
        tmp.write_all(&serde_json::to_vec(index)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }

    fn collect(&self, index: &Index, startup: bool) {
        let live: HashSet<_> = index
            .entries
            .iter()
            .flat_map(|e| &e.blobs)
            .map(|b| format!("{}.bin", b.sha256))
            .collect();
        if let Ok(files) = fs::read_dir(self.dir.join(BLOBS)) {
            for file in files.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if (startup && name.starts_with(".stage-"))
                    || (name.ends_with(".bin") && !live.contains(name.as_ref()))
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }
}
