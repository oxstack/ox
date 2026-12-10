mod bridge;
mod ownership;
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
            pool.start_secondary(&binary, &saved.version, admission)?;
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

    pub(crate) fn stage(&self, binary: &Path, version: &str) -> io::Result<()> {
        self.start_secondary(binary, version, ownership::Slot::Secondary)
    }
    fn start_secondary(
        &self,
        binary: &Path,
        version: &str,
        admission: ownership::Slot,
    ) -> io::Result<()> {
        let generation = generation_dir(binary)
            .ok_or_else(|| io::Error::other("Cannot locate verified package"))?;
        if generation.parent() != self.local.parent() {
            return Err(io::Error::other(
                "The standby must belong to this installation",
            ));
        }
        let mut selected = self.selected.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = &*selected {
            if active.generation == generation {
                return Ok(());
            }
            return Err(io::Error::other(
                "Another release is still serving conversations",
            ));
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
        if backend.probe(version, &id).is_err() {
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
            if let Err(e) = wait_ready(&mut child, &backend, version, &id) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        let mut record = tempfile::NamedTempFile::new_in(&self.state)?;
        serde_json::to_writer(record.as_file_mut(), &backend)?;
        record.as_file().sync_all()?;
        record.persist(self.state.join("session-generation.json"))?;
        *selected = Some(Arc::new(backend));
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
