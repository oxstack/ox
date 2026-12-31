pub(crate) mod absorb;
mod bridge;
pub(crate) mod ownership;
#[cfg(test)]
mod tests;
mod views;

use crate::transport;
use ox_desk_core::host_protocol::{Client, Server};
use ox_host_service::{Paths, managed_install::generation_dir};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) fn write_frame(
    stream: &mut UnixStream,
    frame: &impl serde::Serialize,
) -> io::Result<()> {
    let mut packet = ox_desk_core::asks::ZeroizingBytes(serde_json::to_vec(frame)?);
    packet.0.push(b'\n');
    stream.write_all(&packet)
}
const MAX_FRAME: usize = 64 * 1024 * 1024;

/// The answer to OpenCode work for a conversation on the second engine:
/// OpenCode stays with the primary while both releases run.
pub(crate) const OPENCODE_DURING_UPDATE: &str = "OpenCode runs on the OX release this host has run so far, and this conversation runs on the new release while an update finishes. Try again once the update completes.";
/// One newline-terminated frame, newline included, as the peer sent it.
pub(crate) fn read_line(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX_FRAME || bytes.last() != Some(&b'\n') {
        return Err(io::Error::other("Incomplete or oversized host frame"));
    }
    Ok(bytes)
}
/// Like [`read_line`] without reading past the newline, so the stream can be
/// handed to another reader afterwards.
pub(crate) fn read_first_line(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut byte = [0];
    while bytes.last() != Some(&b'\n') {
        if bytes.len() > MAX_FRAME || stream.read(&mut byte)? == 0 {
            return Err(io::Error::other("Incomplete or oversized host frame"));
        }
        bytes.push(byte[0]);
    }
    Ok(bytes)
}
pub(crate) fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut BufReader<UnixStream>,
) -> io::Result<T> {
    Ok(serde_json::from_slice(&read_line(reader)?)?)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Backend {
    generation: PathBuf,
    version: String,
    primary_at_selection: PathBuf,
    admission: ownership::Slot,
    socket: PathBuf,
    /// The engine has stopped for the primary to take its conversations over at
    /// its next start. Nothing starts it again meanwhile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    absorb: bool,
    /// Fields a newer release wrote, kept when this one rewrites the record.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl Backend {
    fn connect(&self) -> io::Result<UnixStream> {
        let stream = UnixStream::connect(&self.socket)?;
        transport::same_user(&stream)?;
        Ok(stream)
    }
    fn probe(&self, version: &str, host_id: &str) -> io::Result<()> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        write_frame(
            &mut stream,
            &Client::Hello {
                version: ox_desk_core::host_protocol::VERSION,
            },
        )?;
        let reply = read_frame::<Server>(&mut BufReader::new(stream))?;
        if matches!(&reply,Server::Hello{host:Some(host),..} if host.version == version && host.id.as_deref() == Some(host_id))
        {
            return Ok(());
        }
        if let Server::Error { message, .. } = reply {
            return Err(io::Error::new(io::ErrorKind::Unsupported, message));
        }
        Err(io::Error::other(
            "The standby host did not confirm its release and identity",
        ))
    }
}

pub(crate) struct Pool {
    state: PathBuf,
    socket_dir: PathBuf,
    local: PathBuf,
    selected: Mutex<Option<Arc<Backend>>>,
    transition: Mutex<()>,
    listeners: Mutex<Vec<std::sync::Weak<std::sync::mpsc::SyncSender<bridge::Event>>>>,
    owners: ownership::Ownership,
    bridges: std::sync::atomic::AtomicUsize,
    public: PathBuf,
    ranges: Mutex<std::collections::HashMap<PathBuf, Option<(u32, u32)>>>,
    /// The other engine stopped so this host can switch. Do not start it again.
    switching: std::sync::atomic::AtomicBool,
    /// The other engine's drain for `ox host restart`, which this host waits for.
    draining: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Closed merged connections a client can resume from.
    resumable: Mutex<std::collections::VecDeque<views::Kept>>,
}

/// What staging a verified package for new conversations did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Staged {
    /// New conversations start on it.
    Serving,
    /// The other engine still runs work on an older release. New conversations stay
    /// on the newest release that runs until it finishes or its deadline passes.
    Busy,
    /// The package does not accept this host's protocol version. It waits for the
    /// host to be idle, as an update did before rolling handoffs.
    Incompatible,
}

/// The protocol versions a package's host accepts, from `ox-host protocol-range`.
/// A package from before rolling handoffs has no such command.
pub(crate) fn protocol_range(binary: &Path) -> Option<(u32, u32)> {
    let out = Command::new(binary)
        .arg("protocol-range")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let (min, max) = text.trim().split_once(' ')?;
    Some((min.parse().ok()?, max.parse().ok()?))
}

/// Whether a host that accepts `range` can be greeted with `version`.
fn accepts(range: Option<(u32, u32)>, version: u32) -> bool {
    range.is_some_and(|(min, max)| (min..=max).contains(&version))
}

fn binary_of(generation: &Path) -> PathBuf {
    generation
        .join(ox_host_service::managed_install::BIN_DIR)
        .join("ox-host")
}

fn read_selection(state: &Path) -> io::Result<Option<Backend>> {
    match std::fs::File::open(state.join(absorb::SELECTION)) {
        Ok(f) => Ok(Some(serde_json::from_reader(f)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn write_selection(state: &Path, backend: &Backend) -> io::Result<()> {
    let mut record = tempfile::NamedTempFile::new_in(state)?;
    serde_json::to_writer(record.as_file_mut(), backend)?;
    record.as_file().sync_all()?;
    record.persist(state.join(absorb::SELECTION))?;
    std::fs::File::open(state)?.sync_all()
}

fn secondary_paths(state: &Path, backend: &Backend) -> Paths {
    Paths {
        state_dir: state.join(absorb::SECONDARY),
        socket: backend.socket.clone(),
    }
}

/// Before the primary's engine opens its ledger, take over the conversations of a
/// second engine that only finishes older work: one this release replaced, or one
/// stopped for a switch. It must be idle, and this release must read its ledger.
/// A busy engine keeps serving its conversations; [`Pool::watch`] retires it later.
pub(crate) fn absorb_at_startup(paths: &Paths) -> io::Result<()> {
    let Some(mut saved) = read_selection(&paths.state_dir)? else {
        return Ok(());
    };
    let exe = std::env::current_exe()?.canonicalize()?;
    let Some(local) = generation_dir(&exe) else {
        return Ok(());
    };
    let other = secondary_paths(&paths.state_dir, &saved);
    if !saved.absorb {
        if saved.admission != ownership::Slot::Primary && saved.primary_at_selection == local {
            return Ok(());
        }
        if crate::updates::verify_replacement(&exe, &other.state_dir, crate::handover::version())
            .is_err()
        {
            return Ok(());
        }
        let Some((lease, bound)) = quiesce(&other, false)? else {
            return Ok(());
        };
        crate::control::retire_generation(&other, bound)?;
        drop(lease);
        saved.absorb = true;
        write_selection(&paths.state_dir, &saved)?;
    }
    match absorb::merge(&paths.state_dir, &other.state_dir) {
        Ok(()) => absorb::finish(&paths.state_dir),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            // It serves its conversations again until it can retire.
            ox_host_service::errlog::record(&e.to_string());
            saved.absorb = false;
            write_selection(&paths.state_dir, &saved)
        }
        Err(e) => Err(e),
    }
}

impl Pool {
    pub(crate) fn attach(
        self: &Arc<Self>,
        stream: UnixStream,
        id: u64,
        tx: std::sync::mpsc::SyncSender<crate::engine::Message>,
    ) -> io::Result<()> {
        bridge::attach(self.clone(), stream, id, tx)
    }
    pub(crate) fn open(paths: &Paths) -> io::Result<Option<Arc<Self>>> {
        let Some(local) = generation_dir(&std::env::current_exe()?) else {
            return Ok(None);
        };
        let parent = paths
            .socket
            .parent()
            .ok_or_else(|| io::Error::other("Missing socket directory"))?;
        let pool = Arc::new(Self {
            state: paths.state_dir.clone(),
            socket_dir: parent.into(),
            local,
            selected: Default::default(),
            transition: Mutex::new(()),
            listeners: Default::default(),
            bridges: Default::default(),
            owners: ownership::Ownership::open(&paths.state_dir)?,
            public: paths.socket.clone(),
            ranges: Default::default(),
            switching: Default::default(),
            draining: Default::default(),
            resumable: Default::default(),
        });
        let Some(saved) = read_selection(&paths.state_dir)? else {
            // Records left by an interrupted takeover route nothing now.
            absorb::clear_owners(&paths.state_dir)?;
            return Ok(Some(pool));
        };
        if saved.absorb {
            // The takeover waits for this host to be idle. Its engine stays stopped.
            *pool.selected.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(saved));
            return Ok(Some(pool));
        }
        // After this host changes release, the other engine only finishes its work.
        let admission = if saved.primary_at_selection != pool.local {
            ownership::Slot::Primary
        } else {
            saved.admission
        };
        // The saved release may be gone or unable to serve beside this one, for
        // example after a rollback. This release then serves that ledger itself.
        // The host starts either way; the conversations wait for the next try.
        let started = pool.start_secondary(
            &binary_of(&saved.generation),
            &saved.version,
            admission,
            false,
            None,
        );
        if let Err(error) = started.map(|_| ()).or_else(|error| {
            if saved.generation == pool.local {
                return Err(error);
            }
            let own = std::env::current_exe()?.canonicalize()?;
            let version = crate::handover::version();
            crate::updates::verify_replacement(&own, &pool.state.join(absorb::SECONDARY), version)?;
            pool.start_secondary(&own, version, ownership::Slot::Primary, false, None)
                .map(|_| ())
        }) {
            ox_host_service::errlog::record(&format!(
                "Could not start the conversations of OX {}: {error}",
                saved.version
            ));
        }
        Ok(Some(pool))
    }

    pub(crate) fn flush(&self) {
        let until = Instant::now() + Duration::from_millis(250);
        while self.bridges.load(std::sync::atomic::Ordering::Acquire) != 0 && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn current(&self) -> Option<Arc<Backend>> {
        self.selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn session_peer(&self) -> Option<(&Path, PathBuf)> {
        let selected = self.current().filter(|engine| !engine.absorb)?;
        Some((&self.state, selected.socket.clone()))
    }

    /// Whether a second engine is selected. Without one, every conversation is
    /// the primary's and nothing needs a routing record.
    pub(super) fn tracking(&self) -> bool {
        self.current().is_some()
    }

    pub(crate) fn stop(&self) -> io::Result<()> {
        if let Some(backend) = self.current()
            && !backend.absorb
        {
            crate::control::stop(&secondary_paths(&self.state, &backend))?;
        }
        Ok(())
    }

    /// `ox host restart` drains this host. The other engine finishes its turns
    /// within the same bound, and the host waits for it in [`Pool::finish_drain`].
    /// The restarted host starts it again.
    pub(crate) fn drain(self: &Arc<Self>, bound: Duration) {
        let Some(backend) = self.current().filter(|b| !b.absorb) else {
            return;
        };
        let other = secondary_paths(&self.state, &backend);
        self.switching
            .store(true, std::sync::atomic::Ordering::Release);
        let handle = std::thread::spawn(move || {
            if let Err(error) = crate::control::retire_generation(&other, bound) {
                ox_host_service::errlog::record(&format!(
                    "Could not drain the other host release: {error}"
                ));
            }
        });
        *self.draining.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
    }
    pub(crate) fn finish_drain(&self) {
        let handle = self
            .draining
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    /// The verified successor's age belongs to the writer being retired. Package
    /// selection by another updater, a reboot or a later download preserves it.
    pub(crate) fn deadline(
        &self,
        slot: &str,
        running: &Path,
        staged: Option<u64>,
    ) -> io::Result<u64> {
        let path = self.state.join(format!("release-deadline-{slot}.json"));
        let previous: Option<(PathBuf, u64)> = match std::fs::File::open(&path) {
            Ok(f) => Some(serde_json::from_reader(f)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let first = staged.unwrap_or(now()?.saturating_add(7 * 24 * 60 * 60));
        if let Some((old, at)) = &previous
            && old == running
            && *at <= first
        {
            return Ok(*at);
        }
        let mut record = tempfile::NamedTempFile::new_in(&self.state)?;
        serde_json::to_writer(record.as_file_mut(), &(running, first))?;
        record.as_file().sync_all()?;
        record.persist(&path)?;
        Ok(first)
    }

    pub(crate) fn note_secondary_candidate(
        &self,
        target: &Path,
        retire_by: Option<u64>,
        immediate: bool,
    ) -> io::Result<()> {
        if let Some(active) = self.current()
            && generation_dir(target).as_ref() != Some(&active.generation)
        {
            self.deadline("secondary", &active.generation, retire_by)?;
            if immediate {
                let mut intent = tempfile::NamedTempFile::new_in(&self.state)?;
                serde_json::to_writer(intent.as_file_mut(), &target)?;
                intent.as_file().sync_all()?;
                intent.persist(self.state.join("finish-generation-update.json"))?;
            }
        }
        Ok(())
    }

    fn range(&self, binary: &Path) -> Option<(u32, u32)> {
        let mut ranges = self.ranges.lock().unwrap_or_else(|p| p.into_inner());
        *ranges
            .entry(binary.to_owned())
            .or_insert_with(|| protocol_range(binary))
    }

    /// Serve new conversations from `binary` while this engine finishes its work.
    /// An idle second engine on an older release moves to `binary`; a busy one keeps
    /// new conversations until it is idle, its retirement deadline passes, or the
    /// operator asks to install now (`immediate`).
    pub(crate) fn stage(
        &self,
        binary: &Path,
        version: &str,
        retire_by: Option<u64>,
        revision: u64,
        automatic: bool,
        immediate: bool,
    ) -> io::Result<Staged> {
        if !accepts(self.range(binary), ox_desk_core::host_protocol::VERSION) {
            return Ok(Staged::Incompatible);
        }
        let mut force = immediate;
        if let Some(prior) = self.current() {
            if generation_dir(binary).as_ref() == Some(&prior.generation) && !prior.absorb {
                return Ok(Staged::Serving);
            }
            let at = self.deadline("secondary", &prior.generation, retire_by)?;
            force |= automatic && now()? >= at;
        }
        match self.start_secondary(
            binary,
            version,
            ownership::Slot::Secondary,
            force,
            Some(revision),
        ) {
            Ok(true) => Ok(Staged::Serving),
            Ok(false) => Ok(Staged::Busy),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.ranges
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(binary.to_owned(), None);
                Ok(Staged::Incompatible)
            }
            Err(e) => Err(e),
        }
    }

    /// Whether this host may now become `target`. When `target` cannot greet the
    /// other engine, that engine stops once idle, or at `force`, and `target` takes
    /// its conversations over when it starts. [`Pool::abandon_switch`] undoes this
    /// when the switch does not happen.
    pub(crate) fn prepare_switch(
        &self,
        target: &Path,
        version: &str,
        force: bool,
    ) -> io::Result<bool> {
        let generation = generation_dir(target)
            .ok_or_else(|| io::Error::other("Cannot locate verified package"))?;
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active) = self.current() else {
            return Ok(true);
        };
        if active.absorb
            || active.generation == generation
            || self
                .range(target)
                .is_some_and(|(_, max)| accepts(self.range(&binary_of(&active.generation)), max))
        {
            return Ok(true);
        }
        let other = secondary_paths(&self.state, &active);
        let Some((reservation, bound)) = quiesce(&other, force)? else {
            return Ok(false);
        };
        crate::updates::verify_replacement(target, &other.state_dir, version)?;
        self.switching
            .store(true, std::sync::atomic::Ordering::Release);
        let stopped = crate::control::retire_generation(&other, bound).and_then(|()| {
            drop(reservation);
            // A release from before rolling handoffs ignores the record and leaves
            // the conversations for the next release that reads it.
            self.mark_absorb(&active, true)
        });
        if let Err(error) = stopped {
            self.abandon_switch();
            return Err(error);
        }
        Ok(true)
    }

    fn mark_absorb(&self, active: &Backend, absorb: bool) -> io::Result<()> {
        let backend = Backend {
            generation: active.generation.clone(),
            version: active.version.clone(),
            primary_at_selection: active.primary_at_selection.clone(),
            admission: active.admission,
            socket: active.socket.clone(),
            absorb,
            extra: active.extra.clone(),
        };
        self.persist(&backend)?;
        *self.selected.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(backend));
        self.announce();
        Ok(())
    }

    /// The switch prepared by [`Pool::prepare_switch`] did not happen. An engine
    /// stopped for it serves its conversations again.
    pub(crate) fn abandon_switch(&self) {
        if self
            .switching
            .swap(false, std::sync::atomic::Ordering::AcqRel)
            && let Some(active) = self.current()
            && active.absorb
        {
            let result = self
                .mark_absorb(&active, false)
                .and_then(|()| self.revive());
            if let Err(error) = result {
                ox_host_service::errlog::record(&format!(
                    "Could not restart the other host release: {error}"
                ));
            }
        }
    }

    /// Start the selected engine again after it stopped unexpectedly. Its turns
    /// that were running are reported as interrupted by its own ledger.
    fn revive(&self) -> io::Result<()> {
        if self.switching.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(backend) = self.current().filter(|b| !b.absorb) else {
            return Ok(());
        };
        let id = crate::identity::load(&self.state)?.to_string();
        self.ensure_running(&backend, &binary_of(&backend.generation), &id)
    }

    fn persist(&self, backend: &Backend) -> io::Result<()> {
        write_selection(&self.state, backend)
    }

    fn announce(&self) {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|weak| {
                let Some(listener) = weak.upgrade() else {
                    return false;
                };
                // A busy reader sees the selection on its next queued frame.
                !matches!(
                    listener.try_send(bridge::Event::Selection),
                    Err(std::sync::mpsc::TrySendError::Disconnected(_))
                )
            });
    }

    /// Retire a second engine that only finishes older work, so this release
    /// serves alone. Once that engine and this host are both idle, the engine stops
    /// and this host restarts on its own release, which takes the conversations
    /// over before it opens its ledger. Past the engine's retirement deadline, or
    /// after "install now", its turns get the drain bound `ox host restart` gives.
    pub(crate) fn watch(
        self: &Arc<Self>,
        public: Paths,
        tx: std::sync::mpsc::SyncSender<crate::engine::Message>,
    ) -> io::Result<()> {
        let pool = self.clone();
        std::thread::Builder::new()
            .name("session-host-retire".into())
            .spawn(move || {
                let mut reported = None;
                loop {
                    std::thread::sleep(RETIRE_POLL);
                    match pool.retire_into_primary(&public) {
                        Ok(Some(lease)) => {
                            let Ok(exe) = std::env::current_exe().and_then(|e| e.canonicalize())
                            else {
                                continue;
                            };
                            let _ = tx.send(crate::engine::Message::Replace(exe, Some(lease)));
                            return;
                        }
                        Ok(None) => reported = None,
                        Err(error) => {
                            let text = error.to_string();
                            if reported.as_ref() != Some(&text) {
                                ox_host_service::errlog::record(&format!(
                                    "Could not retire the other host release: {text}"
                                ));
                                reported = Some(text);
                            }
                        }
                    }
                }
            })?;
        Ok(())
    }

    /// This host's idle reservation once it may restart to take the other engine's
    /// conversations over. The other engine is checked first, so a busy one never
    /// holds this host's reservation, even briefly.
    fn retire_into_primary(&self, public: &Paths) -> io::Result<Option<UnixStream>> {
        let Some(active) = self.current() else {
            return Ok(None);
        };
        if self.switching.load(std::sync::atomic::Ordering::Acquire)
            || (!active.absorb && active.admission != ownership::Slot::Primary)
        {
            return Ok(None);
        }
        if active.absorb {
            return reserve_primary(public);
        }
        let other = secondary_paths(&self.state, &active);
        let deadline = self.deadline("secondary", &active.generation, None)?;
        let automatic = ox_host_web::host_updates::UPDATES
            .get()
            .is_some_and(|c| c.current().1.mode == ox_host_web::host_updates::Mode::Automatic);
        let force = self.state.join("finish-generation-update.json").exists()
            || (automatic && now()? >= deadline);
        let Some((other_lease, bound)) = quiesce(&other, force)? else {
            return Ok(None);
        };
        // An engine the primary could not take over keeps serving, rather than
        // stopping for a restart that would start it again.
        absorb::check(&self.state, &other.state_dir)?;
        // An idle engine retires only when this host is idle too, since it restarts
        // right after. A forced drain runs first, with this host still serving.
        let primary = if bound.is_zero() {
            let Some(primary) = reserve_primary(public)? else {
                return Ok(None);
            };
            Some(primary)
        } else {
            None
        };
        let own = std::env::current_exe()?.canonicalize()?;
        crate::updates::verify_replacement(&own, &other.state_dir, crate::handover::version())?;
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        if !self.current().is_some_and(|now| Arc::ptr_eq(&now, &active)) {
            return Ok(None);
        }
        crate::control::retire_generation(&other, bound)?;
        drop(other_lease);
        self.mark_absorb(&active, true)?;
        Ok(primary)
    }

    fn start_secondary(
        &self,
        binary: &Path,
        version: &str,
        admission: ownership::Slot,
        force: bool,
        revision: Option<u64>,
    ) -> io::Result<bool> {
        let generation = generation_dir(binary)
            .ok_or_else(|| io::Error::other("Cannot locate verified package"))?;
        if generation.parent() != self.local.parent() {
            return Err(io::Error::other(
                "The standby must belong to this installation",
            ));
        }
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let previous = self.current();
        if let Some(active) = &previous {
            if active.generation == generation && !active.absorb {
                return Ok(true);
            }
            let other = secondary_paths(&self.state, active);
            let Some((reservation, bound)) = quiesce(&other, force)? else {
                return Ok(false);
            };
            crate::updates::verify_replacement(binary, &other.state_dir, version)?;
            crate::control::retire_generation(&other, bound)?;
            drop(reservation);
        }
        let id = crate::identity::load(&self.state)?.to_string();
        use sha2::{Digest, Sha256};
        let hash = hex::encode(Sha256::digest(serde_json::to_vec(&(
            &self.state,
            &generation,
        ))?));
        let backend = Backend {
            generation,
            version: version.into(),
            primary_at_selection: self.local.clone(),
            admission,
            socket: self.socket_dir.join(format!("g-{}.sock", &hash[..16])),
            absorb: false,
            extra: previous
                .as_ref()
                .map(|p| p.extra.clone())
                .unwrap_or_default(),
        };
        let restore = |old: &Option<Arc<Backend>>| -> io::Result<()> {
            if let Some(old) = old.as_ref().filter(|o| !o.absorb) {
                self.ensure_running(old, &binary_of(&old.generation), &id)?;
            }
            Ok(())
        };
        if let Err(error) = self.ensure_running(&backend, binary, &id) {
            restore(&previous)?;
            return Err(error);
        }
        let socket = backend.socket.clone();
        let admit = || -> io::Result<()> {
            self.persist(&backend)?;
            *self.selected.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(backend));
            Ok(())
        };
        if let Some(rev) = revision {
            let controller = ox_host_web::host_updates::UPDATES
                .get()
                .expect("update controller");
            if controller.while_current(rev, admit)?.is_none() {
                crate::control::stop(&Paths {
                    state_dir: self.state.join(absorb::SECONDARY),
                    socket,
                })?;
                restore(&previous)?;
                return Ok(false);
            }
        } else {
            admit()?;
        }
        self.announce();
        Ok(true)
    }

    fn ensure_running(&self, backend: &Backend, binary: &Path, id: &str) -> io::Result<()> {
        if backend.probe(&backend.version, id).is_err() {
            let mut child = Command::new(binary)
                .arg("session-generation")
                .env("OX_SESSION_SUPERVISOR_PID", std::process::id().to_string())
                .env("OX_SESSION_PRIMARY_SOCKET", &self.public)
                .env(
                    "OX_SESSION_PEER_V1",
                    std::env::var_os("OX_HOST_LIFETIME_SOCKET").unwrap_or_default(),
                )
                .arg("--state-dir")
                .arg(&self.state)
                .arg("--socket")
                .arg(&backend.socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()?;
            if let Err(e) = wait_ready(&mut child, backend, &backend.version, id) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Ok(())
    }
}

fn reserve_primary(public: &Paths) -> io::Result<Option<UnixStream>> {
    match crate::updates::reserve(public) {
        Ok(crate::updates::IdleProbe::Reserved(primary)) => Ok(Some(primary)),
        Ok(crate::updates::IdleProbe::Busy(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// How often the primary checks whether a second engine that only finishes older
/// work can retire.
const RETIRE_POLL: Duration = Duration::from_secs(5);

/// Hold the other engine idle before it retires, and how long its drain may take.
/// `None` while it is busy and not forced. Forced work gets the bound
/// `ox host restart` gives running turns; the drain ends when they finish.
fn quiesce(other: &Paths, force: bool) -> io::Result<Option<(Option<UnixStream>, Duration)>> {
    match crate::updates::reserve(other) {
        Ok(crate::updates::IdleProbe::Reserved(lease)) => Ok(Some((Some(lease), Duration::ZERO))),
        Ok(crate::updates::IdleProbe::Busy(_)) if !force => Ok(None),
        Ok(crate::updates::IdleProbe::Busy(_)) => Ok(Some((None, crate::control::DEFAULT_BOUND))),
        // Not running, for example after a crash: there is nothing to drain.
        Err(_) if crate::control::probe(other)?.is_none() => Ok(Some((None, Duration::ZERO))),
        Err(e) => Err(e),
    }
}

fn wait_ready(
    child: &mut Child,
    backend: &Backend,
    version: &str,
    host_id: &str,
) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "Standby host exited during startup ({status})"
            )));
        }
        match backend.probe(version, host_id) {
            Ok(()) => return Ok(()),
            Err(e)
                if Instant::now() < until
                    && matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(40))
            }
            Err(e) => return Err(e),
        }
    }
}

fn now() -> io::Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}
