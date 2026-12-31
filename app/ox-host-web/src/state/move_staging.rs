//! Stages one authenticated move's files without interpreting or activating them.
use super::{State, move_admission::Binding, private_dir, read_registry, write_registry};
use crate::{
    move_manifest::{CHECKOUT, FileSpec, Manifest, PLAN, PORTABLE_TASK, TRANSCRIPT},
    server::Proof,
    worker_checkout::{
        ArchiveChunks, CHUNK,
        connection::{Connection, IDLE},
    },
};
use axum::{body::Bytes, extract::ws::Message};
use ox_host_service::checkout::check_archive_space;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    future::Future,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::time::timeout;

const DIRECTORY: &str = "move-staging";
const RECEIPT: &str = "receipt.json";

impl Manifest {
    fn files(&self) -> Vec<(&'static str, &FileSpec)> {
        let mut files = vec![
            (PLAN, &self.plan),
            (TRANSCRIPT, &self.transcript),
            (CHECKOUT, &self.checkout),
        ];
        if let Some(portable) = &self.portable_task {
            files.push((PORTABLE_TASK, portable));
        }
        files
    }

    fn total_bytes(&self) -> io::Result<u64> {
        self.files()
            .into_iter()
            .try_fold(0u64, |sum, (_, spec)| sum.checked_add(spec.bytes))
            .ok_or_else(|| invalid("Session move size overflows"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub source: String,
    pub target: String,
    pub transfer: String,
    pub manifest: Manifest,
}

impl Offer {
    /// A destination operator approves the manifest, including the digest of
    /// the plan bytes and the two archives inspected by the receiving actor.
    pub(crate) fn binding(&self) -> io::Result<Binding> {
        self.manifest.total_bytes()?;
        if self.manifest.plan.bytes == 0 {
            return Err(invalid("Session move is missing its plan"));
        }
        if self.manifest.portable_task.is_none() && self.manifest.portable_task_has_memories {
            return Err(invalid(
                "Session move cannot declare portable memories without a portable task sidecar",
            ));
        }
        if let Some(portable) = &self.manifest.portable_task {
            crate::move_manifest::check_portable_task_sidecar_size(portable.bytes)?;
        }
        Ok(Binding::for_plan(
            &self.source,
            &self.target,
            &self.transfer,
            &serde_json::to_vec(&self.manifest)?,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub transfer: String,
    pub manifest_sha256: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    offer: Offer,
    device: String,
}

#[derive(Debug)]
pub struct StagedMove {
    pub offer: Offer,
    pub receipt: Receipt,
    pub plan: PathBuf,
    pub transcript: PathBuf,
    pub checkout: PathBuf,
    pub expected_plan: Option<[u8; 32]>,
    pub recovered: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct PreparedReply<T> {
    prepared: T,
}

pub(crate) enum Chunk {
    Bytes(Bytes),
    Finish,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Finish,
}

pub(crate) trait Frames: Send {
    fn request_upload(&mut self) -> impl Future<Output = io::Result<()>> + Send {
        async { Ok(()) }
    }

    fn next(&mut self) -> impl Future<Output = io::Result<Chunk>> + Send;
}

impl Frames for Connection<Message> {
    async fn request_upload(&mut self) -> io::Result<()> {
        self.send(Message::text(r#"{"step":"upload"}"#)).await
    }

    async fn next(&mut self) -> io::Result<Chunk> {
        match Connection::next(self).await? {
            Message::Binary(bytes) => Ok(Chunk::Bytes(bytes)),
            Message::Text(text) => match serde_json::from_str(&text)? {
                Control::Finish => Ok(Chunk::Finish),
            },
            _ => Err(invalid("Expected a session move chunk")),
        }
    }
}

pub(crate) struct Upload {
    state: Arc<Mutex<State>>,
    binding: Binding,
    offer: Offer,
    device: String,
    directory: PathBuf,
    expected_plan: Option<[u8; 32]>,
    admitted_on_open: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activation<T> {
    offer: Offer,
    commit: T,
}

pub struct VerifiedActivation<T> {
    state: Arc<Mutex<State>>,
    device: String,
    binding: Binding,
    source: String,
    transfer: String,
    commit: T,
}

impl<T: serde::de::DeserializeOwned> VerifiedActivation<T> {
    pub(crate) fn open(
        state: Arc<Mutex<State>>,
        device: &str,
        request: &str,
        proof: &Proof,
    ) -> io::Result<Self> {
        let Activation { offer, commit }: Activation<T> = serde_json::from_str(request)?;
        let binding = offer.binding()?;
        if !state.lock().unwrap().prove_move_admission(
            device,
            &proof.nonce,
            &proof.signature,
            request,
            &binding,
        ) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Session move is not approved on this host",
            ));
        }
        Ok(Self {
            state,
            binding,
            device: device.into(),
            source: offer.source,
            transfer: offer.transfer,
            commit,
        })
    }

    /// Called on the destination actor. The same lock guards link and grant
    /// revocation. The actor checks its Prepared record before acquisition.
    pub fn commit<R>(
        self,
        activate: impl FnOnce(&str, &str, [u8; 32], T) -> io::Result<R>,
    ) -> io::Result<R> {
        self.commit_with_grant(|source, transfer, digest, _may_sync_memory, commit| {
            activate(source, transfer, digest, commit)
        })
    }

    /// Commit move activation while also evaluating the live `may_sync_memory` link grant
    /// under the same `State` mutex that guards admission and link revocation.
    pub fn commit_with_grant<R>(
        self,
        activate: impl FnOnce(&str, &str, [u8; 32], bool, T) -> io::Result<R>,
    ) -> io::Result<R> {
        let state = self.state.lock().unwrap();
        state.check_move_admission(&self.device, &self.binding)?;
        let may_sync_memory = state
            .worker_grant(&self.device)
            .is_some_and(|g| g.may_sync_memory && g.source == self.source);
        activate(
            &self.source,
            &self.transfer,
            self.binding.digest(),
            may_sync_memory,
            self.commit,
        )
    }
}

impl Upload {
    /// The transport authenticates `device` from the paired connection, then
    /// passes the raw signed JSON offer and its proof here.
    pub(crate) fn open(
        state: Arc<Mutex<State>>,
        device: &str,
        request: &str,
        proof: &Proof,
    ) -> io::Result<Self> {
        let offer: Offer = serde_json::from_str(request)?;
        let binding = offer.binding()?;
        let (directory, expected_plan, admitted_on_open) = {
            let mut state = state.lock().unwrap();
            if !state.prove_worker(device, &proof.nonce, &proof.signature, request) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Session move is not approved on this host",
                ));
            }
            state.check_move_peer(device, &binding)?;
            let expected_plan = state.expected_move_plan(device, &binding)?;
            let directory = state.dir.join(DIRECTORY);
            if offer.manifest.portable_task_has_memories
                && let Err(err) = state.check_move_memory_sync(device, &offer.source)
            {
                if expected_plan.is_some()
                    && !transfer_is_published(&directory.join(&offer.transfer))
                {
                    let _ = state.clear_unpublished_move_admission(device, &binding);
                }
                return Err(err);
            }
            let had_admission = state.has_move_admission(&offer.transfer)?;
            if expected_plan.is_some() {
                state.admit_move_offer(device, &binding)?;
            }
            state.check_move_admission(device, &binding)?;
            (
                directory,
                expected_plan,
                expected_plan.is_some() && !had_admission,
            )
        };
        Ok(Self {
            state,
            binding,
            offer,
            device: device.into(),
            directory,
            expected_plan,
            admitted_on_open,
        })
    }

    fn check(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.check_move_admission(&self.device, &self.binding)?;
        if self.offer.manifest.portable_task_has_memories
            && let Err(err) = state.check_move_memory_sync(&self.device, &self.offer.source)
        {
            self.rollback_unpublished_memory_admission_locked(&mut state, &err);
            return Err(err);
        }
        Ok(())
    }

    fn rollback_unpublished_memory_admission_locked(&self, state: &mut State, err: &io::Error) {
        if (self.admitted_on_open || self.expected_plan.is_some())
            && crate::move_manifest::is_memory_sharing_disabled_error(err)
            && !transfer_is_published(&self.directory.join(&self.offer.transfer))
        {
            let _ = state.clear_unpublished_move_admission(&self.device, &self.binding);
        }
    }

    fn rollback_unpublished_memory_admission(&self, err: &io::Error) {
        if (self.admitted_on_open || self.expected_plan.is_some())
            && crate::move_manifest::is_memory_sharing_disabled_error(err)
        {
            let mut state = self.state.lock().unwrap();
            self.rollback_unpublished_memory_admission_locked(&mut state, err);
        }
    }

    fn staged(&self, recovered: bool) -> StagedMove {
        let path = self.directory.join(&self.offer.transfer);
        StagedMove {
            offer: self.offer.clone(),
            receipt: Receipt {
                transfer: self.offer.transfer.clone(),
                manifest_sha256: self.binding.digest(),
            },
            plan: path.join(PLAN),
            transcript: path.join(TRANSCRIPT),
            checkout: path.join(CHECKOUT),
            expected_plan: self.expected_plan,
            recovered,
        }
    }

    /// Verify previously published files before recovering a lost receipt.
    async fn existing(&self) -> io::Result<Option<StagedMove>> {
        self.check()?;
        let root = self.directory.clone();
        let path = root.join(&self.offer.transfer);
        let offer = self.offer.clone();
        let device = self.device.clone();
        let (found, actual_has_memories) = tokio::task::spawn_blocking(move || {
            if !private_directory_exists(&root)? || !private_directory_exists(&path)? {
                return Ok((false, false));
            }
            let saved = read_registry::<Option<Saved>>(&path.join(RECEIPT))?
                .ok_or_else(|| invalid("Staged session move has no receipt"))?;
            if saved.offer != offer || saved.device != device {
                return Err(invalid("Staged files belong to a different session move"));
            }
            for (name, spec) in offer.manifest.files() {
                verify_file(&path.join(name), spec)?;
            }
            let mut actual_has_memories = false;
            if offer.manifest.portable_task.is_some() {
                let bytes = fs::read(path.join(PORTABLE_TASK))?;
                actual_has_memories = sidecar_bytes_have_memories(&bytes)?;
                if actual_has_memories && !offer.manifest.portable_task_has_memories {
                    return Err(invalid(
                        "Staged session move sidecar contains memories not declared in manifest",
                    ));
                }
            }
            File::open(root)?.sync_all()?;
            Ok((true, actual_has_memories))
        })
        .await??;
        self.check()?;
        if actual_has_memories {
            let mut state = self.state.lock().unwrap();
            if let Err(err) = state.check_move_memory_sync(&self.device, &self.offer.source) {
                self.rollback_unpublished_memory_admission_locked(&mut state, &err);
                return Err(err);
            }
        }
        Ok(found.then(|| self.staged(true)))
    }

    /// The three declared payloads arrive in manifest order. Only a Finish
    /// after their exact lengths and hashes allows the stage to be published.
    async fn receive(&self, frames: &mut impl Frames) -> io::Result<StagedMove> {
        let mut changes = self.state.lock().unwrap().changed.subscribe();
        if let Err(err) = self.check() {
            self.rollback_unpublished_memory_admission(&err);
            return Err(err);
        }
        let stage = self.stage(frames);
        tokio::pin!(stage);
        let stage = loop {
            tokio::select! {
                biased;
                change = changes.changed() => {
                    if let Err(err) = change.map_err(io::Error::other).and_then(|()| self.check()) {
                        self.rollback_unpublished_memory_admission(&err);
                        return Err(err);
                    }
                }
                result = &mut stage => match result {
                    Ok(stage) => break stage,
                    Err(err) => {
                        self.rollback_unpublished_memory_admission(&err);
                        return Err(err);
                    }
                },
            }
        };

        // Serialize publication with registration and grant revocation, as for
        // a worker checkout. An existing destination belongs to its first receipt.
        {
            let mut state = self.state.lock().unwrap();
            state.check_move_admission(&self.device, &self.binding)?;
            if self.offer.manifest.portable_task_has_memories
                && let Err(err) = state.check_move_memory_sync(&self.device, &self.offer.source)
            {
                self.rollback_unpublished_memory_admission_locked(&mut state, &err);
                return Err(err);
            }
            let dest = self.directory.join(&self.offer.transfer);
            match fs::symlink_metadata(&dest) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::rename(stage.path(), &dest)?;
                    File::open(&self.directory)?.sync_all()?;
                    return Ok(self.staged(false));
                }
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        self.existing()
            .await?
            .ok_or_else(|| invalid("Staged session move disappeared"))
    }

    /// The destination actor validates and imports the local files before an
    /// actor preparation can be reported. A retry still needs that decision.
    pub(crate) async fn prepare_with<T: Send + 'static>(
        &self,
        frames: &mut impl Frames,
        prepare: impl FnOnce(StagedMove) -> io::Result<T> + Send + 'static,
    ) -> io::Result<PreparedReply<T>> {
        let staged = match self.existing().await? {
            Some(staged) => staged,
            None => {
                self.check()?;
                if let Err(err) = frames.request_upload().await {
                    let _ = self.check();
                    return Err(err);
                }
                self.receive(frames).await?
            }
        };
        self.check()?;
        let prepared = tokio::task::spawn_blocking(move || prepare(staged)).await??;
        self.check()?;
        Ok(PreparedReply { prepared })
    }

    async fn stage(&self, frames: &mut impl Frames) -> io::Result<tempfile::TempDir> {
        private_dir(&self.directory)?;
        File::open(self.directory.parent().expect("state directory"))?.sync_all()?;
        let stage = tempfile::Builder::new()
            .prefix(".incoming-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.directory)?;
        let bytes = self.offer.manifest.total_bytes()?;
        check_archive_space(&File::open(stage.path())?, bytes).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("The destination needs room for {bytes} move bytes"),
            )
        })?;
        for (name, spec) in self.offer.manifest.files() {
            if name == PORTABLE_TASK {
                crate::move_manifest::check_portable_task_sidecar_size(spec.bytes)?;
                let mut buf = Vec::with_capacity(spec.bytes as usize);
                let mut chunks = ArchiveChunks::new(spec.bytes);
                while !chunks.complete() {
                    let Chunk::Bytes(chunk) = timeout(IDLE, frames.next()).await?? else {
                        return Err(invalid("Incomplete session move file"));
                    };
                    chunks.write(&mut buf, &chunk).await?;
                }
                if <[u8; 32]>::from(chunks.digest()) != spec.sha256 {
                    return Err(invalid("Session move file checksum differs"));
                }
                // Parse and verify `memories` strictly in RAM (rejecting duplicate `"memories"`
                // keys or non-array/non-null types) BEFORE creating or writing any sidecar file
                // on disk. For memory-bearing sidecars, hold the `State` mutex (serialized with
                // grant revocation) across BOTH the live `may_sync_memory` + admission checks AND
                // creating/writing/syncing the sidecar file so revocation cannot complete before
                // memory bytes hit disk.
                let actual_has_memories = sidecar_bytes_have_memories(&buf)?;
                if actual_has_memories || self.offer.manifest.portable_task_has_memories {
                    let mut state = self.state.lock().unwrap();
                    state.check_move_admission(&self.device, &self.binding)?;
                    if let Err(err) = state.check_move_memory_sync(&self.device, &self.offer.source)
                    {
                        self.rollback_unpublished_memory_admission_locked(&mut state, &err);
                        return Err(err);
                    }
                    if actual_has_memories && !self.offer.manifest.portable_task_has_memories {
                        return Err(invalid(
                            "Session move sidecar contains memories not declared in manifest",
                        ));
                    }
                    write_staged_sidecar(&stage.path().join(name), &buf)?;
                } else {
                    self.check()?;
                    write_staged_sidecar(&stage.path().join(name), &buf)?;
                }
                continue;
            }
            let file = OpenOptions::new()
                .mode(0o600)
                .create_new(true)
                .write(true)
                .open(stage.path().join(name))?;
            let mut file = tokio::fs::File::from_std(file);
            let mut chunks = ArchiveChunks::new(spec.bytes);
            while !chunks.complete() {
                let Chunk::Bytes(chunk) = timeout(IDLE, frames.next()).await?? else {
                    return Err(invalid("Incomplete session move file"));
                };
                chunks.write(&mut file, &chunk).await?;
            }
            if <[u8; 32]>::from(chunks.digest()) != spec.sha256 {
                return Err(invalid("Session move file checksum differs"));
            }
            file.sync_all().await?;
        }
        if !matches!(timeout(IDLE, frames.next()).await??, Chunk::Finish) {
            return Err(invalid("Expected the end of the session move"));
        }
        write_registry(
            stage.path(),
            RECEIPT,
            &Saved {
                offer: self.offer.clone(),
                device: self.device.clone(),
            },
        )?;
        Ok(stage)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    pub(crate) request: String,
    pub(crate) proof: Proof,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
enum StageReply<T> {
    Upload,
    Error {
        message: String,
    },
    Prepared {
        transfer: String,
        manifest_sha256: [u8; 32],
        prepared: T,
    },
}

/// Serve a single transfer after the HTTP layer has verified the paired
/// identity. This connection does not grant a move or activate the receiver.
pub(crate) async fn stage_socket<T: Serialize + Send + 'static>(
    state: Arc<Mutex<State>>,
    device: &str,
    connection: &mut Connection<Message>,
    prepare: impl FnOnce(StagedMove) -> io::Result<T> + Send + 'static,
) -> io::Result<()> {
    let Message::Text(text) = timeout(IDLE, Connection::next(connection)).await?? else {
        return Err(invalid("Expected a signed session move offer"));
    };
    let open: Open = serde_json::from_str(&text)?;
    let upload = Upload::open(state, device, &open.request, &open.proof)?;
    let prepared = upload.prepare_with(connection, prepare).await?;
    let reply = StageReply::Prepared {
        transfer: upload.offer.transfer.clone(),
        manifest_sha256: upload.binding.digest(),
        prepared: prepared.prepared,
    };
    connection
        .send(Message::text(serde_json::to_string(&reply)?))
        .await
}

pub(crate) async fn send_files_for_prepare<T: serde::de::DeserializeOwned>(
    socket: &mut Connection<tokio_tungstenite::tungstenite::Message>,
    offer: &Offer,
    directory: &Path,
) -> io::Result<T> {
    use tokio::io::AsyncReadExt;
    use tokio_tungstenite::tungstenite::Message as Frame;

    async fn reply<T: serde::de::DeserializeOwned>(
        socket: &mut Connection<tokio_tungstenite::tungstenite::Message>,
    ) -> io::Result<StageReply<T>> {
        let Frame::Text(text) = socket.next().await? else {
            return Err(invalid("Expected a session move reply"));
        };
        Ok(serde_json::from_str(&text)?)
    }
    let mut state = reply(socket).await?;
    if matches!(state, StageReply::Upload) {
        let mut buffer = vec![0; CHUNK];
        for (name, spec) in offer.manifest.files() {
            let mut file = tokio::fs::File::open(directory.join(name)).await?;
            let mut remaining = spec.bytes;
            let mut hash = Sha256::new();
            while remaining > 0 {
                let len = remaining.min(CHUNK as u64) as usize;
                file.read_exact(&mut buffer[..len]).await?;
                hash.update(&buffer[..len]);
                socket
                    .send(Frame::Binary(Bytes::copy_from_slice(&buffer[..len])))
                    .await?;
                remaining -= len as u64;
            }
            if file.read(&mut buffer[..1]).await? != 0
                || <[u8; 32]>::from(hash.finalize()) != spec.sha256
            {
                return Err(invalid(
                    "The source files changed while sending the session.",
                ));
            }
        }
        socket.send(Frame::text(r#"{"step":"finish"}"#)).await?;
        state = reply(socket).await?;
    }
    match state {
        StageReply::Prepared {
            transfer,
            manifest_sha256,
            prepared,
        } if transfer == offer.transfer && manifest_sha256 == offer.manifest.sha256()? => {
            Ok(prepared)
        }
        StageReply::Error { message } => Err(io::Error::other(message)),
        _ => Err(invalid(
            "The destination prepared a different session move.",
        )),
    }
}

pub(crate) async fn send_error(connection: &Connection<Message>, error: &io::Error) {
    let payload = StageReply::<()>::Error {
        message: error.to_string(),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = connection.send(Message::text(text)).await;
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn transfer_is_published(dest: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(dest),
        Err(err) if err.kind() == io::ErrorKind::NotFound
    )
}

fn write_staged_sidecar(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sidecar_bytes_have_memories(bytes: &[u8]) -> io::Result<bool> {
    struct MemoriesField(bool);

    impl<'de> Deserialize<'de> for MemoriesField {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct MemoriesVisitor;

            impl<'de> serde::de::Visitor<'de> for MemoriesVisitor {
                type Value = MemoriesField;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an array or null for portable task memories")
                }

                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MemoriesField(false))
                }

                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MemoriesField(false))
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut has_any = false;
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                        has_any = true;
                    }
                    Ok(MemoriesField(has_any))
                }
            }

            deserializer.deserialize_any(MemoriesVisitor)
        }
    }

    struct SidecarMemories(bool);

    impl<'de> Deserialize<'de> for SidecarMemories {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ObjectVisitor;

            impl<'de> serde::de::Visitor<'de> for ObjectVisitor {
                type Value = SidecarMemories;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object for portable task sidecar")
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut seen_memories = false;
                    let mut has_memories = false;
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        if key == "memories" {
                            if seen_memories {
                                return Err(serde::de::Error::duplicate_field("memories"));
                            }
                            seen_memories = true;
                            let MemoriesField(non_empty) = map.next_value::<MemoriesField>()?;
                            has_memories = non_empty;
                        } else {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    Ok(SidecarMemories(has_memories))
                }
            }

            deserializer.deserialize_map(ObjectVisitor)
        }
    }

    serde_json::from_slice::<SidecarMemories>(bytes)
        .map(|SidecarMemories(has_memories)| has_memories)
        .map_err(|err| invalid(&format!("Invalid portable task sidecar JSON: {err}")))
}

fn private_directory_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => private_dir(path).map(|()| true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Run under the host's startup lock before accepting uploads.
pub(crate) fn recover(state: &Path) -> io::Result<()> {
    let directory = state.join(DIRECTORY);
    if private_directory_exists(&directory)? {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".incoming-")
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        File::open(&directory)?.sync_all()?;
    }
    Ok(())
}

fn verify_file(path: &Path, spec: &FileSpec) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() != spec.bytes
    {
        return Err(invalid("Staged session move file changed"));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if <[u8; 32]>::from(hash.finalize()) != spec.sha256 {
        return Err(invalid("Staged session move file checksum differs"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        Purpose, digest,
        move_admission::tests::{SOURCE, TARGET, TRANSFER, accept_moves, fixture, pair, sign},
    };
    use p256::ecdsa::SigningKey;

    const P: &[u8] = br#"{"session":"move-fixture"}"#;
    const T: &[u8] = b"archived conversation";
    const C: &[u8] = b"portable checkout";

    struct Fixture {
        dir: tempfile::TempDir,
        state: Arc<Mutex<State>>,
        device: String,
        key: SigningKey,
        offer: Offer,
    }

    impl Fixture {
        fn approved() -> Self {
            let (dir, mut state, _) = fixture();
            let (device, key) = pair(&mut state, SOURCE);
            accept_moves(&mut state, &device, true);
            let spec = |bytes: &[u8]| FileSpec {
                bytes: bytes.len() as u64,
                sha256: Sha256::digest(bytes).into(),
            };
            let offer = Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: TRANSFER.into(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: None,
                    portable_task_has_memories: false,
                },
            };
            let plan = Binding::for_plan(SOURCE, TARGET, TRANSFER, P);
            state.reserve_move_plan(&device, &plan).unwrap();
            state
                .admit_reserved_move(&device, &plan, &offer.binding().unwrap())
                .unwrap();
            Self {
                dir,
                state: Arc::new(Mutex::new(state)),
                device,
                key,
                offer,
            }
        }

        fn open(&self, offer: &Offer) -> io::Result<Upload> {
            let request = serde_json::to_string(offer)?;
            let proof = self.proof(&request);
            Upload::open(self.state.clone(), &self.device, &request, &proof)
        }

        fn proof(&self, request: &str) -> Proof {
            let nonce = self
                .state
                .lock()
                .unwrap()
                .challenge(&self.device, Purpose::Worker, None)
                .unwrap();
            let signature = sign(&self.key, &format!("{nonce}.{}", digest(request)));
            Proof { nonce, signature }
        }
    }

    fn chunks() -> Vec<Chunk> {
        [&P[..3], &P[3..], T, C]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect()
    }

    struct TestFrames<F>(F);

    impl<F: FnMut() -> io::Result<Chunk> + Send> Frames for TestFrames<F> {
        async fn next(&mut self) -> io::Result<Chunk> {
            (self.0)()
        }
    }

    async fn receive(upload: &Upload, chunks: Vec<Chunk>) -> io::Result<StagedMove> {
        let mut chunks = chunks.into_iter();
        let mut frames = TestFrames(|| Ok(chunks.next().expect("planned chunk")));
        fn require_send<T: Send>(value: T) -> T {
            value
        }
        require_send(upload.receive(&mut frames)).await
    }

    #[tokio::test]
    async fn durable_stage_recovers_the_same_receipt_even_when_two_uploads_race() {
        let mut f = Fixture::approved();
        let original = f.open(&f.offer).unwrap();
        let duplicate = f.open(&f.offer).unwrap();
        assert!(original.existing().await.unwrap().is_none());
        let (a, b) = tokio::join!(receive(&original, chunks()), receive(&duplicate, chunks()));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.recovered, b.recovered);
        assert_eq!(a.receipt, b.receipt);
        for (file, expected) in [(&a.plan, P), (&a.transcript, T), (&a.checkout, C)] {
            assert_eq!(fs::read(file).unwrap(), expected);
            assert_eq!(fs::metadata(file).unwrap().mode() & 0o077, 0);
        }
        let abandoned = f.dir.path().join(DIRECTORY).join(".incoming-abandoned");
        fs::create_dir(&abandoned).unwrap();
        recover(f.dir.path()).unwrap();
        assert!(!abandoned.exists());
        f.state = Arc::new(Mutex::new(crate::state::move_admission::tests::reload(
            f.dir.path(),
        )));
        let retry = f.open(&f.offer).unwrap();
        assert_eq!(retry.existing().await.unwrap().unwrap().receipt, a.receipt);
        fs::write(&a.checkout, vec![0; C.len()]).unwrap();
        assert!(retry.existing().await.is_err());
    }

    #[tokio::test]
    async fn rejects_changed_manifest_or_bytes_and_drops_failed_stages() {
        let f = Fixture::approved();
        let mut changed = f.offer.clone();
        changed.manifest.checkout.sha256[0] ^= 1;
        assert!(f.open(&changed).is_err());
        let mut wrong_digest = chunks();
        wrong_digest[2] = Chunk::Bytes(vec![0; T.len()].into());
        let mut extra = chunks();
        extra.insert(extra.len() - 1, Chunk::Bytes(Bytes::from_static(b"extra")));
        for bad in [
            vec![Chunk::Finish],
            vec![Chunk::Bytes(vec![0; CHUNK + 1].into())],
            vec![Chunk::Bytes(vec![0; P.len() + 1].into())],
            wrong_digest,
            extra,
        ] {
            let upload = f.open(&f.offer).unwrap();
            assert!(receive(&upload, bad).await.is_err());
            assert!(upload.existing().await.unwrap().is_none());
            assert_eq!(
                fs::read_dir(f.dir.path().join(DIRECTORY)).unwrap().count(),
                0
            );
        }
    }

    #[tokio::test]
    async fn revocation_before_publication_denies_the_existing_upload() {
        let f = Fixture::approved();
        let upload = f.open(&f.offer).unwrap();
        let mut chunks = chunks().into_iter();
        let mut frames = TestFrames(|| {
            let chunk = chunks.next().unwrap();
            if matches!(chunk, Chunk::Finish) {
                f.state.lock().unwrap().revoke_move_admission(TRANSFER)?;
            }
            Ok(chunk)
        });
        let result = upload.receive(&mut frames).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(upload.existing().await.is_err());
        assert_eq!(
            fs::read_dir(f.dir.path().join(DIRECTORY)).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn a_staged_receipt_cannot_stand_in_for_the_receiving_actors_preparation() {
        #[derive(Debug, Serialize)]
        struct ActorPreparation {
            native: String,
        }

        let f = Fixture::approved();
        let upload = f.open(&f.offer).unwrap();
        let mut payload = chunks().into_iter();
        let mut frames = TestFrames(|| Ok(payload.next().unwrap()));
        let rejected = upload
            .prepare_with(&mut frames, |staged| -> io::Result<ActorPreparation> {
                assert!(!staged.recovered);
                assert_eq!(fs::read(staged.plan)?, P);
                Err(invalid("Destination actor rejected the checkout"))
            })
            .await
            .unwrap_err();
        assert_eq!(
            rejected.to_string(),
            "Destination actor rejected the checkout"
        );
        assert!(upload.existing().await.unwrap().is_some());

        let retry = f.open(&f.offer).unwrap();
        let mut no_upload = TestFrames(|| panic!("a staged retry does not need the files again"));
        let result = retry
            .prepare_with(&mut no_upload, |staged| {
                assert!(staged.recovered);
                assert_eq!(fs::read(staged.checkout)?, C);
                Ok(ActorPreparation {
                    native: "imported-on-destination".into(),
                })
            })
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({"prepared":{"native":"imported-on-destination"}})
        );
    }

    #[tokio::test]
    async fn signed_websocket_stage_retries_without_sending_the_files_again() {
        use axum::{Router, extract::WebSocketUpgrade, routing::get};
        use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

        let f = Fixture::approved();
        let state = f.state.clone();
        let device = f.device.clone();
        let app = Router::new().route(
            "/",
            get(move |ws: WebSocketUpgrade| async move {
                ws.max_message_size(CHUNK).max_frame_size(CHUNK).on_upgrade(
                    move |socket| async move {
                        let mut connection = Connection::open(socket);
                        stage_socket(state, &device, &mut connection, |staged| {
                            assert_eq!(staged.expected_plan, Some(Sha256::digest(P).into()));
                            assert_eq!(fs::read(staged.transcript)?, T);
                            assert_eq!(fs::read(staged.checkout)?, C);
                            Ok(serde_json::json!({
                                "transfer": staged.receipt.transfer,
                                "has_working_checkout": true,
                            }))
                        })
                        .await
                        .unwrap();
                        connection.finish().await;
                    },
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let running = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sender_files = tempfile::tempdir().unwrap();
        for (name, bytes) in [(PLAN, P), (TRANSCRIPT, T), (CHECKOUT, C)] {
            fs::write(sender_files.path().join(name), bytes).unwrap();
        }
        for first_upload in [true, false] {
            let (socket, _) = connect_async(format!("ws://{address}")).await.unwrap();
            let mut socket = Connection::open(socket);
            let request = serde_json::to_string(&f.offer).unwrap();
            let proof = f.proof(&request);
            socket
                .send(ClientMessage::text(
                    serde_json::json!({
                        "request": request,
                        "proof": {"nonce": proof.nonce, "signature": proof.signature},
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
            let reply: serde_json::Value =
                send_files_for_prepare(&mut socket, &f.offer, sender_files.path())
                    .await
                    .unwrap();
            assert_eq!(
                reply,
                serde_json::json!({"transfer":TRANSFER,"has_working_checkout":true})
            );
            if first_upload {
                for name in [PLAN, TRANSCRIPT, CHECKOUT] {
                    fs::remove_file(sender_files.path().join(name)).unwrap();
                }
            } else {
                assert!(matches!(
                    socket.next().await.unwrap(),
                    ClientMessage::Close(_)
                ));
            }
        }
        running.abort();
    }

    #[test]
    fn destination_commit_rechecks_the_exact_signed_move_under_the_revocation_lock() {
        let f = Fixture::approved();
        let make_request =
            |commit| serde_json::json!({"offer": f.offer, "commit": commit}).to_string();
        let request = make_request("source released");
        let open = |proof: &Proof| {
            VerifiedActivation::<String>::open(f.state.clone(), &f.device, &request, proof)
        };
        assert!(open(&f.proof(&make_request("different operation"))).is_err());
        let accepted = open(&f.proof(&request)).unwrap();
        let checked = accepted
            .commit(|source, transfer, digest, commit| {
                assert_eq!(source, SOURCE);
                assert_eq!(transfer, TRANSFER);
                assert_eq!(digest, f.offer.manifest.sha256().unwrap());
                Ok(commit)
            })
            .unwrap();
        assert_eq!(checked, "source released");

        let accepted = open(&f.proof(&request)).unwrap();
        f.state
            .lock()
            .unwrap()
            .revoke_move_admission(TRANSFER)
            .unwrap();
        let rejected =
            accepted.commit::<()>(|_, _, _, _| panic!("revocation must stop activation"));
        assert_eq!(
            rejected.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[tokio::test]
    async fn revocation_during_import_withholds_the_actors_reply() {
        let f = Fixture::approved();
        let upload = f.open(&f.offer).unwrap();
        let mut payload = chunks().into_iter();
        let mut frames = TestFrames(|| Ok(payload.next().unwrap()));
        let state = f.state.clone();
        let result = upload
            .prepare_with(&mut frames, move |_| {
                state.lock().unwrap().revoke_move_admission(TRANSFER)?;
                Ok("actor prepared")
            })
            .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn a_published_path_cannot_redirect_to_another_directory() {
        let f = Fixture::approved();
        let root = f.dir.path().join(DIRECTORY);
        private_dir(&root).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.join(TRANSFER)).unwrap();
        let upload = f.open(&f.offer).unwrap();
        assert!(upload.existing().await.is_err());
        assert!(receive(&upload, chunks()).await.is_err());
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn websocket_stage_streams_and_verifies_optional_portable_task_sidecar_and_preserves_legacy_digest()
     {
        use axum::{Router, extract::WebSocketUpgrade, routing::get};
        use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

        const PORTABLE_BYTES: &[u8] = br#"{"schema_version":1,"objective":"Carry sidecar"}"#;
        let (dir, mut raw_state, _) = fixture();
        let (device, key) = pair(&mut raw_state, SOURCE);
        accept_moves(&mut raw_state, &device, true);
        let spec = |bytes: &[u8]| FileSpec {
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let manifest_with_sidecar = Manifest {
            plan: spec(P),
            transcript: spec(T),
            checkout: spec(C),
            portable_task: Some(spec(PORTABLE_BYTES)),
            portable_task_has_memories: false,
        };
        let legacy_manifest = manifest_with_sidecar.without_portable_task();
        let legacy_json = serde_json::to_string(&legacy_manifest).unwrap();
        assert!(
            !legacy_json.contains("portable_task"),
            "legacy 3-file manifest must omit portable_task completely for older peers: {legacy_json}"
        );

        let offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: manifest_with_sidecar,
        };
        let plan = Binding::for_plan(SOURCE, TARGET, TRANSFER, P);
        raw_state.reserve_move_plan(&device, &plan).unwrap();
        raw_state
            .admit_reserved_move(&device, &plan, &offer.binding().unwrap())
            .unwrap();
        let state = Arc::new(Mutex::new(raw_state));
        let f = Fixture {
            dir,
            state: state.clone(),
            device: device.clone(),
            key,
            offer: offer.clone(),
        };

        let app = Router::new().route(
            "/",
            get(move |ws: WebSocketUpgrade| async move {
                ws.max_message_size(CHUNK).max_frame_size(CHUNK).on_upgrade(
                    move |socket| async move {
                        let mut connection = Connection::open(socket);
                        stage_socket(state, &device, &mut connection, |staged| {
                            let dir = staged.plan.parent().unwrap();
                            assert_eq!(fs::read(dir.join(PORTABLE_TASK))?, PORTABLE_BYTES);
                            Ok(serde_json::json!({
                                "transfer": staged.receipt.transfer,
                                "portable_verified": true,
                            }))
                        })
                        .await
                        .unwrap();
                        connection.finish().await;
                    },
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let running = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sender_files = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            (PLAN, P),
            (TRANSCRIPT, T),
            (CHECKOUT, C),
            (PORTABLE_TASK, PORTABLE_BYTES),
        ] {
            fs::write(sender_files.path().join(name), bytes).unwrap();
        }
        let (socket, _) = connect_async(format!("ws://{address}")).await.unwrap();
        let mut socket = Connection::open(socket);
        let request = serde_json::to_string(&f.offer).unwrap();
        let proof = f.proof(&request);
        socket
            .send(ClientMessage::text(
                serde_json::json!({
                    "request": request,
                    "proof": {"nonce": proof.nonce, "signature": proof.signature},
                })
                .to_string(),
            ))
            .await
            .unwrap();
        let reply: serde_json::Value =
            send_files_for_prepare(&mut socket, &f.offer, sender_files.path())
                .await
                .unwrap();
        assert_eq!(
            reply,
            serde_json::json!({"transfer": TRANSFER, "portable_verified": true})
        );
        running.abort();
    }

    #[test]
    fn manifest_admission_rejects_oversized_portable_task_sidecar_before_staging() {
        let mut f = Fixture::approved();
        f.offer.manifest.portable_task = Some(FileSpec {
            bytes: crate::move_manifest::MAX_PORTABLE_TASK_SIDECAR_BYTES + 1,
            sha256: [7u8; 32],
        });
        let err = f
            .offer
            .binding()
            .expect_err("oversized sidecar must fail manifest binding");
        assert!(
            err.to_string().contains("exceeds size limit"),
            "unexpected error: {err}"
        );
        let request = serde_json::to_string(&f.offer).unwrap();
        let proof = f.proof(&request);
        let upload_err = match Upload::open(f.state.clone(), &f.device, &request, &proof) {
            Ok(_) => panic!("Upload::open must reject oversized portable_task manifest"),
            Err(err) => err,
        };
        assert!(
            upload_err.to_string().contains("exceeds size limit"),
            "unexpected Upload::open error: {upload_err}"
        );
    }

    fn dir_contains_bytes(root: &Path, needle: &[u8]) -> bool {
        let Ok(entries) = fs::read_dir(root) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(ft) = entry.file_type()
                && ((ft.is_dir() && dir_contains_bytes(&path, needle))
                    || (ft.is_file()
                        && fs::read(&path)
                            .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))))
            {
                return true;
            }
        }
        false
    }

    fn set_sync_memory(state: &mut State, device: &str, allow: bool) {
        let before = state.worker_grant(device).unwrap().clone();
        state
            .edit_worker(
                device,
                &before,
                before.may_launch,
                before.ceiling,
                Some(allow),
                Some(before.may_accept_moves),
            )
            .unwrap();
    }

    #[tokio::test]
    async fn revoked_may_sync_memory_blocks_declared_undeclared_and_midstream_memory_sidecars_without_touching_disk_and_allows_memory_free_fallback()
     {
        const SECRET_NEEDLE: &[u8] = b"REVOKED_MEMORY_MUST_NEVER_REACH_DISK";
        const SIDECAR_WITH_MEM: &[u8] = br#"{"schema_version":1,"objective":"Carry task","memories":[{"id":"m-secret","text":"REVOKED_MEMORY_MUST_NEVER_REACH_DISK"}]}"#;
        const SIDECAR_NO_MEM: &[u8] = br#"{"schema_version":1,"objective":"Carry task","memories":[],"withheld_unshared_memories":1,"memory_transfer_disabled":true}"#;

        let (dir, mut raw_state, _) = fixture();
        let (device, key) = pair(&mut raw_state, SOURCE);
        accept_moves(&mut raw_state, &device, true);
        assert!(raw_state.worker_grant(&device).unwrap().may_sync_memory);

        let spec = |bytes: &[u8]| FileSpec {
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let plan_binding = Binding::for_plan(SOURCE, TARGET, TRANSFER, P);
        // 1. Reserve while `may_sync_memory` is enabled (matching an after-turn reservation).
        raw_state.reserve_move_plan(&device, &plan_binding).unwrap();

        // 2. Operator revokes `may_sync_memory` while `may_accept_moves` remains enabled.
        set_sync_memory(&mut raw_state, &device, false);
        let state = Arc::new(Mutex::new(raw_state));

        let declared_mem_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: Manifest {
                plan: spec(P),
                transcript: spec(T),
                checkout: spec(C),
                portable_task: Some(spec(SIDECAR_WITH_MEM)),
                portable_task_has_memories: true,
            },
        };
        let f = Fixture {
            dir,
            state: state.clone(),
            device: device.clone(),
            key,
            offer: declared_mem_offer.clone(),
        };

        // 2a. Declared memory-bearing offer is rejected at `Upload::open` BEFORE admitting the
        //     manifest or creating any staging directory.
        let open_err = match f.open(&declared_mem_offer) {
            Ok(_) => panic!(
                "Upload::open must reject memory-bearing offer when may_sync_memory is false"
            ),
            Err(err) => err,
        };
        assert_eq!(open_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &open_err
        ));
        assert!(!f.dir.path().join(DIRECTORY).exists());
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));

        // 2b. Lying/stale sender omits `portable_task_has_memories` (`false`) on another reserved
        //     transfer and streams a sidecar with non-empty `memories`: rejected in RAM before
        //     creating or writing `portable-task-v1.json` on disk!
        const LYING_TRANSFER: &str = "11111111-2222-4333-8444-555555555555";
        {
            let mut locked = f.state.lock().unwrap();
            let lying_plan = Binding::for_plan(SOURCE, TARGET, LYING_TRANSFER, P);
            locked.reserve_move_plan(&f.device, &lying_plan).unwrap();
        }
        let lying_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: LYING_TRANSFER.into(),
            manifest: Manifest {
                plan: spec(P),
                transcript: spec(T),
                checkout: spec(C),
                portable_task: Some(spec(SIDECAR_WITH_MEM)),
                portable_task_has_memories: false,
            },
        };
        let lying_upload = f.open(&lying_offer).unwrap();
        let lying_chunks: Vec<Chunk> = [P, T, C, SIDECAR_WITH_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let lying_err = receive(&lying_upload, lying_chunks)
            .await
            .expect_err("lying sidecar with memories must be rejected before disk write");
        assert_eq!(lying_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &lying_err
        ));
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
        assert!(!f.dir.path().join(DIRECTORY).join(LYING_TRANSFER).exists());

        // Even when `may_sync_memory` IS enabled, lying (`portable_task_has_memories == false`
        // with non-empty `memories`) is rejected in RAM before writing to disk!
        const LYING_ALLOWED_TRANSFER: &str = "22222222-3333-4444-8555-666666666666";
        {
            let mut locked = f.state.lock().unwrap();
            set_sync_memory(&mut locked, &f.device, true);
            let plan = Binding::for_plan(SOURCE, TARGET, LYING_ALLOWED_TRANSFER, P);
            locked.reserve_move_plan(&f.device, &plan).unwrap();
        }
        let mut lying_when_allowed = lying_offer.clone();
        lying_when_allowed.transfer = LYING_ALLOWED_TRANSFER.into();
        let lying_allowed_upload = f.open(&lying_when_allowed).unwrap();
        let lying_allowed_chunks: Vec<Chunk> = [P, T, C, SIDECAR_WITH_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let lying_allowed_err = receive(&lying_allowed_upload, lying_allowed_chunks)
            .await
            .expect_err("undeclared memories must fail manifest integrity check");
        assert_eq!(lying_allowed_err.kind(), io::ErrorKind::InvalidData);
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));

        // 2c. Mid-stream revocation on `TRANSFER`: `Upload::open` runs while `may_sync_memory`
        //     is true, then operator revokes `may_sync_memory` before the sidecar arrives.
        //     `receive` aborts without writing memories to disk AND rolls back unpublished
        //     admission so the sender's rebuilt memory-free offer succeeds on the same `TRANSFER`!
        let midstream_upload = f.open(&declared_mem_offer).unwrap();
        let mut stream_items = [P, T, C, SIDECAR_WITH_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish]);
        let mut step = 0usize;
        let state_for_revoke = f.state.clone();
        let device_for_revoke = f.device.clone();
        let mut frames = TestFrames(move || {
            step += 1;
            if step == 3 {
                let mut locked = state_for_revoke.lock().unwrap();
                set_sync_memory(&mut locked, &device_for_revoke, false);
            }
            Ok(stream_items.next().unwrap())
        });
        let mid_err = midstream_upload
            .receive(&mut frames)
            .await
            .expect_err("mid-stream may_sync_memory revocation must abort before writing sidecar");
        assert_eq!(mid_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &mid_err
        ));
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
        assert!(!f.dir.path().join(DIRECTORY).join(TRANSFER).exists());

        // 3. Sender rebuilds without memories (`portable_task_has_memories: false`, `memories: []`)
        //    and retries on the SAME reserved `TRANSFER`: succeeds cleanly!
        let rebuilt_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: Manifest {
                plan: spec(P),
                transcript: spec(T),
                checkout: spec(C),
                portable_task: Some(spec(SIDECAR_NO_MEM)),
                portable_task_has_memories: false,
            },
        };
        let rebuilt_upload = f.open(&rebuilt_offer).unwrap();
        let rebuilt_chunks: Vec<Chunk> = [P, T, C, SIDECAR_NO_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let staged = receive(&rebuilt_upload, rebuilt_chunks).await.unwrap();
        assert_eq!(staged.offer.transfer, TRANSFER);
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
        let staged_sidecar = fs::read(staged.plan.parent().unwrap().join(PORTABLE_TASK)).unwrap();
        assert_eq!(staged_sidecar, SIDECAR_NO_MEM);
    }

    #[tokio::test]
    async fn duplicate_memories_json_keys_and_invalid_memories_types_are_rejected_before_writing_to_disk()
     {
        const SECRET_NEEDLE: &[u8] = b"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK";
        const DUP_FIRST: &[u8] = br#"{"memories":[{"id":"m1","text":"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK"}],"memories":[]}"#;
        const DUP_SECOND: &[u8] = br#"{"memories":[],"memories":[{"id":"m1","text":"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK"}]}"#;
        const DUP_ESCAPED: &[u8] = br#"{"\u006demories":[{"id":"m1","text":"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK"}],"memories":[]}"#;
        const DUP_EMPTY: &[u8] = br#"{"memories":[],"memories":[]}"#;
        const NON_ARRAY_OBJ: &[u8] =
            br#"{"memories":{"id":"m1","text":"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK"}}"#;
        const NON_ARRAY_STR: &[u8] =
            br#"{"memories":"DUPLICATE_MEMORIES_KEY_SECRET_NEVER_ON_DISK"}"#;
        const VALID_NULL_MEM: &[u8] = br#"{"schema_version":1,"memories":null}"#;

        // Direct parser checks for null, empty array, non-empty array, non-array, and duplicate keys.
        assert!(!sidecar_bytes_have_memories(VALID_NULL_MEM).unwrap());
        assert!(!sidecar_bytes_have_memories(br#"{"memories":[]}"#).unwrap());
        assert!(sidecar_bytes_have_memories(br#"{"memories":[{"id":"m1"}]}"#).unwrap());
        for bad in [
            DUP_FIRST,
            DUP_SECOND,
            DUP_ESCAPED,
            DUP_EMPTY,
            NON_ARRAY_OBJ,
            NON_ARRAY_STR,
            br#"[]"#.as_slice(),
        ] {
            assert_eq!(
                sidecar_bytes_have_memories(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }

        // End-to-end staging check: even if a sender sends `{"memories":[{...}],"memories":[]}`
        // with `portable_task_has_memories: false` while `may_sync_memory` is false (or true),
        // staging rejects the duplicate `"memories"` key in RAM before writing a single byte to disk!
        let (dir, mut raw_state, _) = fixture();
        let (device, key) = pair(&mut raw_state, SOURCE);
        accept_moves(&mut raw_state, &device, true);
        set_sync_memory(&mut raw_state, &device, false);

        let spec = |bytes: &[u8]| FileSpec {
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let state = Arc::new(Mutex::new(raw_state));
        let f = Fixture {
            dir,
            state,
            device,
            key,
            offer: Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: TRANSFER.into(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: None,
                    portable_task_has_memories: false,
                },
            },
        };

        for (idx, payload) in [DUP_FIRST, DUP_SECOND, DUP_ESCAPED, NON_ARRAY_OBJ]
            .into_iter()
            .enumerate()
        {
            let transfer = format!("33333333-4444-4555-8666-77777777770{idx}");
            {
                let mut locked = f.state.lock().unwrap();
                let plan = Binding::for_plan(SOURCE, TARGET, &transfer, P);
                locked.reserve_move_plan(&f.device, &plan).unwrap();
            }
            let offer = Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: transfer.clone(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: Some(spec(payload)),
                    portable_task_has_memories: false,
                },
            };
            let upload = f.open(&offer).unwrap();
            let chunks: Vec<Chunk> = [P, T, C, payload]
                .into_iter()
                .map(|part| Chunk::Bytes(Bytes::from_static(part)))
                .chain([Chunk::Finish])
                .collect();
            let err = receive(&upload, chunks).await.expect_err(
                "duplicate or malformed memories key must be rejected before disk write",
            );
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
            assert!(!f.dir.path().join(DIRECTORY).join(&transfer).exists());
        }

        // Valid `{"memories":null}` stages cleanly when `may_sync_memory` is disabled.
        const NULL_TRANSFER: &str = "33333333-4444-4555-8666-777777777799";
        {
            let mut locked = f.state.lock().unwrap();
            let plan = Binding::for_plan(SOURCE, TARGET, NULL_TRANSFER, P);
            locked.reserve_move_plan(&f.device, &plan).unwrap();
        }
        let null_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: NULL_TRANSFER.into(),
            manifest: Manifest {
                plan: spec(P),
                transcript: spec(T),
                checkout: spec(C),
                portable_task: Some(spec(VALID_NULL_MEM)),
                portable_task_has_memories: false,
            },
        };
        let null_upload = f.open(&null_offer).unwrap();
        let null_chunks: Vec<Chunk> = [P, T, C, VALID_NULL_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let staged = receive(&null_upload, null_chunks).await.unwrap();
        assert_eq!(
            fs::read(staged.plan.parent().unwrap().join(PORTABLE_TASK)).unwrap(),
            VALID_NULL_MEM
        );
    }

    #[tokio::test]
    async fn revocation_before_existing_or_check_or_concurrent_sidecar_write_rolls_back_admission_and_never_writes_memories()
     {
        const SECRET_NEEDLE: &[u8] = b"CONCURRENT_REVOCATION_SECRET_NEVER_ON_DISK";
        const SIDECAR_WITH_MEM: &[u8] = br#"{"schema_version":1,"objective":"Carry task","memories":[{"id":"m1","text":"CONCURRENT_REVOCATION_SECRET_NEVER_ON_DISK"}]}"#;
        const SIDECAR_NO_MEM: &[u8] = br#"{"schema_version":1,"objective":"Carry task","memories":[],"withheld_unshared_memories":1,"memory_transfer_disabled":true}"#;

        let (dir, mut raw_state, _) = fixture();
        let (device, key) = pair(&mut raw_state, SOURCE);
        accept_moves(&mut raw_state, &device, true);
        let spec = |bytes: &[u8]| FileSpec {
            bytes: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        };
        let state = Arc::new(Mutex::new(raw_state));
        let f = Fixture {
            dir,
            state,
            device,
            key,
            offer: Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: TRANSFER.into(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: None,
                    portable_task_has_memories: false,
                },
            },
        };

        let make_offers = |transfer: &str| {
            let mem_offer = Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: transfer.into(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: Some(spec(SIDECAR_WITH_MEM)),
                    portable_task_has_memories: true,
                },
            };
            let rebuilt_offer = Offer {
                source: SOURCE.into(),
                target: TARGET.into(),
                transfer: transfer.into(),
                manifest: Manifest {
                    plan: spec(P),
                    transcript: spec(T),
                    checkout: spec(C),
                    portable_task: Some(spec(SIDECAR_NO_MEM)),
                    portable_task_has_memories: false,
                },
            };
            (mem_offer, rebuilt_offer)
        };

        // 1. Revocation after `Upload::open` (admission) and BEFORE `existing()` / `prepare_with()`:
        //    rolls back admission so a rebuilt memory-free manifest succeeds on the SAME transfer!
        const T_BEFORE_EXISTING: &str = "44444444-5555-4666-8777-888888888801";
        {
            let mut locked = f.state.lock().unwrap();
            set_sync_memory(&mut locked, &f.device, true);
            let plan = Binding::for_plan(SOURCE, TARGET, T_BEFORE_EXISTING, P);
            locked.reserve_move_plan(&f.device, &plan).unwrap();
        }
        let (mem_offer_1, rebuilt_offer_1) = make_offers(T_BEFORE_EXISTING);
        let upload_1 = f.open(&mem_offer_1).unwrap();
        {
            let mut locked = f.state.lock().unwrap();
            assert!(locked.has_move_admission(T_BEFORE_EXISTING).unwrap());
            set_sync_memory(&mut locked, &f.device, false);
        }
        let mut never_stream = TestFrames(|| panic!("must abort in existing() before upload"));
        let err_1 = upload_1
            .prepare_with(&mut never_stream, |_| Ok("unreachable"))
            .await
            .expect_err("revocation before existing() must fail prepare_with");
        assert_eq!(err_1.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &err_1
        ));
        assert!(
            !f.state
                .lock()
                .unwrap()
                .has_move_admission(T_BEFORE_EXISTING)
                .unwrap(),
            "existing() memory-policy failure must roll back unpublished admission"
        );
        let rebuilt_upload_1 = f
            .open(&rebuilt_offer_1)
            .expect("rebuilt memory-free manifest must not conflict after existing() rollback");
        let rebuilt_chunks_1: Vec<Chunk> = [P, T, C, SIDECAR_NO_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let staged_1 = receive(&rebuilt_upload_1, rebuilt_chunks_1).await.unwrap();
        assert_eq!(staged_1.offer.transfer, T_BEFORE_EXISTING);

        // 2. Revocation after `existing()` returned `Ok(None)` and BEFORE `check()`:
        //    rolls back admission so a rebuilt memory-free manifest succeeds on the SAME transfer!
        const T_BEFORE_CHECK: &str = "44444444-5555-4666-8777-888888888802";
        {
            let mut locked = f.state.lock().unwrap();
            set_sync_memory(&mut locked, &f.device, true);
            let plan = Binding::for_plan(SOURCE, TARGET, T_BEFORE_CHECK, P);
            locked.reserve_move_plan(&f.device, &plan).unwrap();
        }
        let (mem_offer_2, rebuilt_offer_2) = make_offers(T_BEFORE_CHECK);
        let upload_2 = f.open(&mem_offer_2).unwrap();
        assert!(upload_2.existing().await.unwrap().is_none());
        {
            let mut locked = f.state.lock().unwrap();
            assert!(locked.has_move_admission(T_BEFORE_CHECK).unwrap());
            set_sync_memory(&mut locked, &f.device, false);
        }
        let err_2 = upload_2
            .check()
            .expect_err("revocation before check() must fail");
        assert_eq!(err_2.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &err_2
        ));
        assert!(
            !f.state
                .lock()
                .unwrap()
                .has_move_admission(T_BEFORE_CHECK)
                .unwrap(),
            "check() memory-policy failure must roll back unpublished admission"
        );
        let rebuilt_upload_2 = f
            .open(&rebuilt_offer_2)
            .expect("rebuilt memory-free manifest must not conflict after check() rollback");
        let rebuilt_chunks_2: Vec<Chunk> = [P, T, C, SIDECAR_NO_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let staged_2 = receive(&rebuilt_upload_2, rebuilt_chunks_2).await.unwrap();
        assert_eq!(staged_2.offer.transfer, T_BEFORE_CHECK);

        // 3. Concurrent revocation serialized with the final sidecar check+write under the
        //    `State` mutex: revoker holds `State` lock right as the sidecar chunk finishes
        //    buffering in RAM, revokes `may_sync_memory`, and verifies `stage()` sees the
        //    revocation under the lock without writing a single memory byte to disk!
        const T_CONCURRENT_WRITE: &str = "44444444-5555-4666-8777-888888888803";
        {
            let mut locked = f.state.lock().unwrap();
            set_sync_memory(&mut locked, &f.device, true);
            let plan = Binding::for_plan(SOURCE, TARGET, T_CONCURRENT_WRITE, P);
            locked.reserve_move_plan(&f.device, &plan).unwrap();
        }
        let (mem_offer_3, rebuilt_offer_3) = make_offers(T_CONCURRENT_WRITE);
        let upload_3 = f.open(&mem_offer_3).unwrap();

        let (at_sidecar_tx, at_sidecar_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (lock_held_tx, lock_held_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let state_for_thread = f.state.clone();
        let device_for_thread = f.device.clone();
        let root_for_thread = f.dir.path().to_path_buf();
        let revoker = std::thread::spawn(move || {
            at_sidecar_rx.recv().unwrap();
            let mut locked = state_for_thread.lock().unwrap();
            lock_held_tx.send(()).unwrap();
            // Give `stage()` time to finish SHA-256 + JSON parsing in RAM and contend on `state.lock()`.
            std::thread::sleep(std::time::Duration::from_millis(15));
            assert!(
                !dir_contains_bytes(&root_for_thread, SECRET_NEEDLE),
                "sidecar must never be written before acquiring State lock"
            );
            set_sync_memory(&mut locked, &device_for_thread, false);
        });

        let mut items_3 = [P, T, C, SIDECAR_WITH_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish]);
        let mut idx_3 = 0usize;
        let mut frames_3 = TestFrames(move || {
            let chunk = items_3.next().unwrap();
            idx_3 += 1;
            if idx_3 == 4 {
                at_sidecar_tx.send(()).unwrap();
                lock_held_rx.recv().unwrap();
            }
            Ok(chunk)
        });
        let err_3 = upload_3
            .receive(&mut frames_3)
            .await
            .expect_err("concurrent revocation under State lock must block sidecar write");
        revoker.join().unwrap();
        assert_eq!(err_3.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::move_manifest::is_memory_sharing_disabled_error(
            &err_3
        ));
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
        assert!(
            !f.dir
                .path()
                .join(DIRECTORY)
                .join(T_CONCURRENT_WRITE)
                .exists()
        );

        let rebuilt_upload_3 = f
            .open(&rebuilt_offer_3)
            .expect("rebuilt memory-free manifest must succeed after concurrent revocation");
        let rebuilt_chunks_3: Vec<Chunk> = [P, T, C, SIDECAR_NO_MEM]
            .into_iter()
            .map(|part| Chunk::Bytes(Bytes::from_static(part)))
            .chain([Chunk::Finish])
            .collect();
        let staged_3 = receive(&rebuilt_upload_3, rebuilt_chunks_3).await.unwrap();
        assert_eq!(staged_3.offer.transfer, T_CONCURRENT_WRITE);
        assert!(!dir_contains_bytes(f.dir.path(), SECRET_NEEDLE));
    }
}
