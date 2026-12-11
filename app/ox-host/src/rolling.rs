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
    let mut packet = serde_json::to_vec(frame)?;
    packet.push(b'\n');
    stream.write_all(&packet)
}
const MAX_FRAME: usize = 64 * 1024 * 1024;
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
        });
        let selected = match std::fs::File::open(paths.state_dir.join("session-generation.json")) {
            Ok(f) => Some(serde_json::from_reader::<_, Backend>(f)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(saved) = selected {
            let admission =
                if saved.primary_at_selection != pool.local && saved.generation != pool.local {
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
                crate::updates::verify_replacement(
                    &own,
                    &pool.state.join("session-generations/secondary"),
                    version,
                )?;
                pool.start_secondary(&own, version, ownership::Slot::Primary, false, None)
                    .map(|_| ())
            }) {
                ox_host_service::errlog::record(&format!(
                    "Could not start the conversations of OX {}: {error}",
                    saved.version
                ));
            }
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
    pub(crate) fn stop(&self) -> io::Result<()> {
        let selected = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(backend) = selected {
            let paths = Paths {
                state_dir: self.state.clone(),
                socket: backend.socket.clone(),
            };
            crate::control::stop(&paths)?;
        }
        Ok(())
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
        let selected = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(active) = selected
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

    pub(crate) fn finish_forced_update(&self) -> io::Result<()> {
        let path = self.state.join("finish-generation-update.json");
        let target: PathBuf = match std::fs::File::open(&path) {
            Ok(f) => serde_json::from_reader(f)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let running = std::env::current_exe()?.canonicalize()?;
        if target == running && self.converge(&running, crate::handover::version(), true, true)? {
            std::fs::remove_file(path)?;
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
    /// new conversations until it is idle or its retirement deadline passes.
    pub(crate) fn stage(
        &self,
        binary: &Path,
        version: &str,
        retire_by: Option<u64>,
        revision: u64,
        automatic: bool,
    ) -> io::Result<Staged> {
        if !accepts(self.range(binary), ox_desk_core::host_protocol::VERSION) {
            return Ok(Staged::Incompatible);
        }
        let prior = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut force = false;
        if let Some(prior) = prior {
            if generation_dir(binary).as_ref() == Some(&prior.generation) {
                return Ok(Staged::Serving);
            }
            let at = self.deadline("secondary", &prior.generation, retire_by)?;
            force = automatic && now()? >= at;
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
    /// other engine, that engine first moves its ledger to `target`: it is stopped
    /// once idle, or at `force`, and `target` starts it again after the switch.
    pub(crate) fn prepare_switch(
        &self,
        target: &Path,
        version: &str,
        force: bool,
    ) -> io::Result<bool> {
        let generation = generation_dir(target)
            .ok_or_else(|| io::Error::other("Cannot locate verified package"))?;
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(active) = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return Ok(true);
        };
        if active.generation == generation
            || self
                .range(target)
                .is_some_and(|(_, max)| accepts(self.range(&binary_of(&active.generation)), max))
        {
            return Ok(true);
        }
        let other = Paths {
            state_dir: self.state.join("session-generations/secondary"),
            socket: active.socket.clone(),
        };
        let Some((reservation, bound)) = quiesce(&other, force)? else {
            return Ok(false);
        };
        crate::updates::verify_replacement(target, &other.state_dir, version)?;
        self.switching
            .store(true, std::sync::atomic::Ordering::Release);
        crate::control::retire_generation(&other, bound)?;
        drop(reservation);
        // A release from before rolling handoffs ignores the record. Keep it for
        // the next release that reads it.
        if self.range(target).is_none() {
            return Ok(true);
        }
        let backend = Backend {
            socket: active.socket.clone(),
            generation,
            version: version.into(),
            primary_at_selection: self.local.clone(),
            admission: ownership::Slot::Primary,
            extra: active.extra.clone(),
        };
        self.persist(&backend)?;
        *self.selected.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(backend));
        self.announce();
        Ok(true)
    }

    /// The switch prepared by [`Pool::prepare_switch`] did not happen.
    pub(crate) fn abandon_switch(&self) {
        self.switching
            .store(false, std::sync::atomic::Ordering::Release);
    }

    /// Start the selected engine again after it stopped unexpectedly. Its turns
    /// that were running are reported as interrupted by its own ledger.
    fn revive(&self) -> io::Result<()> {
        if self.switching.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        let _transition = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(backend) = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return Ok(());
        };
        let id = crate::identity::load(&self.state)?.to_string();
        self.ensure_running(&backend, &binary_of(&backend.generation), &id)
    }

    fn persist(&self, backend: &Backend) -> io::Result<()> {
        let mut record = tempfile::NamedTempFile::new_in(&self.state)?;
        serde_json::to_writer(record.as_file_mut(), backend)?;
        record.as_file().sync_all()?;
        record.persist(self.state.join("session-generation.json"))?;
        std::fs::File::open(&self.state)?.sync_all()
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

    pub(crate) fn converge(
        &self,
        binary: &Path,
        version: &str,
        immediate: bool,
        automatic: bool,
    ) -> io::Result<bool> {
        let prior = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(prior) = prior else { return Ok(true) };
        if prior.generation == self.local || prior.admission != ownership::Slot::Primary {
            return Ok(true);
        }
        let deadline = self.deadline("secondary", &prior.generation, None)?;
        self.start_secondary(
            binary,
            version,
            ownership::Slot::Primary,
            immediate || (automatic && now()? >= deadline),
            None,
        )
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
        let previous = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(active) = &previous {
            if active.generation == generation {
                return Ok(true);
            }
            let other = Paths {
                state_dir: self.state.join("session-generations/secondary"),
                socket: active.socket.clone(),
            };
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
            extra: previous
                .as_ref()
                .map(|p| p.extra.clone())
                .unwrap_or_default(),
        };
        if let Err(error) = self.ensure_running(&backend, binary, &id) {
            if let Some(old) = previous {
                self.ensure_running(&old, &binary_of(&old.generation), &id)?;
            }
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
                    state_dir: self.state.join("session-generations/secondary"),
                    socket,
                })?;
                if let Some(old) = previous {
                    self.ensure_running(&old, &binary_of(&old.generation), &id)?;
                }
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

/// Hold the other engine idle before it retires, and how long its drain may take.
/// `None` while it is busy and not forced. Forced work gets the same 30 seconds
/// a forced primary update gives a running turn.
fn quiesce(other: &Paths, force: bool) -> io::Result<Option<(Option<UnixStream>, Duration)>> {
    match crate::updates::reserve(other) {
        Ok(crate::updates::IdleProbe::Reserved(lease)) => Ok(Some((Some(lease), Duration::ZERO))),
        Ok(crate::updates::IdleProbe::Busy(_)) if !force => Ok(None),
        Ok(crate::updates::IdleProbe::Busy(_)) => Ok(Some((None, Duration::from_secs(30)))),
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
