mod bridge;
pub(crate) mod ownership;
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
pub(crate) fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut BufReader<UnixStream>,
) -> io::Result<T> {
    const MAX: usize = 64 * 1024 * 1024;
    let mut bytes = Vec::new();
    reader
        .take((MAX + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX || bytes.last() != Some(&b'\n') {
        return Err(io::Error::other("Incomplete or oversized host frame"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Backend {
    generation: PathBuf,
    version: String,
    primary_at_selection: PathBuf,
    admission: ownership::Slot,
    socket: PathBuf,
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
        if matches!(reply,Server::Hello{host:Some(host),..} if host.version == version && host.id.as_deref() == Some(host_id))
        {
            return Ok(());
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
        });
        let selected = match std::fs::File::open(paths.state_dir.join("session-generation.json")) {
            Ok(f) => Some(serde_json::from_reader::<_, Backend>(f)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(saved) = selected {
            let binary = saved
                .generation
                .join(ox_host_service::managed_install::BIN_DIR)
                .join("ox-host");
            let admission =
                if saved.primary_at_selection != pool.local && saved.generation != pool.local {
                    ownership::Slot::Primary
                } else {
                    saved.admission
                };
            pool.start_secondary(&binary, &saved.version, admission, false, None)?;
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
    pub(crate) fn stage(
        &self,
        binary: &Path,
        version: &str,
        retire_by: Option<u64>,
        revision: u64,
    ) -> io::Result<()> {
        let prior = self
            .selected
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(prior) = prior
            && generation_dir(binary).as_ref() != Some(&prior.generation)
        {
            // Leave both serving releases available when an even newer package arrives.
            // The primary gets first choice of the next package as soon as it retires.
            if prior.generation != self.local {
                return Ok(());
            }
            self.deadline("secondary", &prior.generation, retire_by)?;
        }
        self.start_secondary(
            binary,
            version,
            ownership::Slot::Secondary,
            false,
            Some(revision),
        )
        .map(|_| ())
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
            let reservation = match crate::updates::reserve(&other)? {
                crate::updates::IdleProbe::Reserved(lease) => Some(lease),
                crate::updates::IdleProbe::Busy(_) if !force => return Ok(false),
                crate::updates::IdleProbe::Busy(_) => None,
            };
            crate::updates::verify_replacement(binary, &other.state_dir, version)?;
            crate::control::retire_generation(
                &other,
                if reservation.is_some() {
                    Duration::ZERO
                } else {
                    Duration::from_secs(30)
                },
            )?;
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
        };
        if let Err(error) = self.ensure_running(&backend, binary, &id) {
            if let Some(old) = previous {
                self.ensure_running(
                    &old,
                    &old.generation
                        .join(ox_host_service::managed_install::BIN_DIR)
                        .join("ox-host"),
                    &id,
                )?;
            }
            return Err(error);
        }
        let socket = backend.socket.clone();
        let admit = || -> io::Result<()> {
            let mut record = tempfile::NamedTempFile::new_in(&self.state)?;
            serde_json::to_writer(record.as_file_mut(), &backend)?;
            record.as_file().sync_all()?;
            record.persist(self.state.join("session-generation.json"))?;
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
                    self.ensure_running(
                        &old,
                        &old.generation
                            .join(ox_host_service::managed_install::BIN_DIR)
                            .join("ox-host"),
                        &id,
                    )?;
                }
                return Ok(false);
            }
        } else {
            admit()?;
        }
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
        Ok(true)
    }

    fn ensure_running(&self, backend: &Backend, binary: &Path, id: &str) -> io::Result<()> {
        if backend.probe(&backend.version, id).is_err() {
            let mut child = Command::new(binary)
                .arg("session-generation")
                .env("OX_SESSION_SUPERVISOR_PID", std::process::id().to_string())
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
