//! A selected host gets one startup attempt before its predecessor takes over.
//! Only the process holding the host socket lock may arm or consume the record.
use ox_host_service::{
    Paths,
    managed_install::{BIN_DIR, generation_dir, package_store},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    os::unix::{fs::symlink, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize, Serialize)]
pub(crate) struct Attempt {
    old: PathBuf,
    next: PathBuf,
    started: bool,
}

const FILE: &str = "update-startup.json";

impl Attempt {
    pub fn record(state: &Path, old: &Path, next: &Path) -> io::Result<Option<Self>> {
        let Some(store) = package_store(old) else {
            return Ok(None);
        };
        let Some(old) = generation_dir(old) else {
            return Ok(None);
        };
        let Some(next) = generation_dir(next) else {
            return Ok(None);
        };
        if old == next
            || next.parent() != Some(&store)
            || Some(&old) != store.join("previous").canonicalize().ok().as_ref()
        {
            return Ok(None);
        }
        let attempt = Self {
            old,
            next,
            started: false,
        };
        attempt.save(state)?;
        Ok(Some(attempt))
    }

    fn save(&self, state: &Path) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(state)?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.as_file().sync_all()?;
        file.persist(state.join(FILE))?;
        File::open(state)?.sync_all()
    }

    pub fn read(state: &Path, binary: &Path) -> io::Result<Option<Self>> {
        let file = match File::open(state.join(FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let attempt: Self = serde_json::from_reader(file)?;
        Ok((generation_dir(binary).as_ref() == Some(&attempt.next)).then_some(attempt))
    }

    pub fn begin(&mut self, state: &Path) -> io::Result<()> {
        if self.started {
            return Err(io::Error::other(
                "The selected OX host exited during startup",
            ));
        }
        self.started = true;
        self.save(state)
    }

    pub fn ready(state: &Path) -> io::Result<()> {
        fs::remove_file(state.join(FILE))?;
        File::open(state)?.sync_all()
    }

    fn restore(&self) -> io::Result<PathBuf> {
        let store = self
            .next
            .parent()
            .ok_or_else(|| io::Error::other("No OX store"))?;
        let lock = File::options()
            .read(true)
            .write(true)
            .open(store.join("update.lock"))?;
        lock.try_lock()?;
        // Another updater can select a different package before a failed host
        // finishes unwinding. Never undo that selection or execute its target.
        if !store.ends_with(".ox-desktop")
            || self.old.parent() != Some(store)
            || self.old == self.next
            || self.old != store.join("previous").canonicalize()?
            || self.next != store.join("current").canonicalize()?
            || !self.old.join(".ready").is_file()
        {
            return Err(io::Error::other(
                "The selected or previous OX package changed",
            ));
        }
        let mut rejected = tempfile::NamedTempFile::new_in(store)?;
        serde_json::to_writer(rejected.as_file_mut(), &self.next)?;
        rejected.as_file().sync_all()?;
        rejected.persist(store.join("host-start-failed.json"))?;
        let temp = tempfile::tempdir_in(store)?;
        let link = temp.path().join("current");
        symlink(&self.old, &link)?;
        fs::rename(link, store.join("current"))?;
        File::open(store)?.sync_all()?;
        Ok(self.old.join(BIN_DIR).join("ox-host"))
    }

    pub fn rollback(&self, cause: &io::Error) -> io::Result<PathBuf> {
        self.restore()
            .inspect(|binary| {
                eprintln!(
                    "OX host startup failed ({cause}). Restarting {}.",
                    binary.display()
                );
            })
            .map_err(|e| {
                io::Error::other(format!(
                    "OX host startup failed ({cause}). Could not restore the previous package: {e}"
                ))
            })
    }
}

pub fn launch(binary: &Path, paths: &Paths) -> io::Error {
    Command::new(binary)
        .arg("run")
        .arg("--state-dir")
        .arg(&paths.state_dir)
        .arg("--socket")
        .arg(&paths.socket)
        .exec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(store: &Path, name: &str) -> PathBuf {
        let generation = store.join(name);
        let bin = generation.join(BIN_DIR);
        fs::create_dir_all(&bin).unwrap();
        fs::write(generation.join(".ready"), name).unwrap();
        File::create(bin.join("ox-host")).unwrap();
        generation
    }

    #[test]
    fn a_crash_before_ready_restores_the_exact_predecessor() {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().canonicalize().unwrap().join(".ox-desktop");
        let old = release(&store, "old");
        let new = release(&store, "new");
        symlink(&old, store.join("previous")).unwrap();
        symlink(&new, store.join("current")).unwrap();
        File::create(store.join("update.lock")).unwrap();
        let bin = |dir: &Path| dir.join(BIN_DIR).join("ox-host");
        let state = root.path();
        Attempt::record(state, &bin(&old), &bin(&new))
            .unwrap()
            .unwrap();
        assert!(Attempt::read(state, &bin(&old)).unwrap().is_none());
        let mut first = Attempt::read(state, &bin(&new)).unwrap().unwrap();
        first.begin(state).unwrap();
        let mut restarted = Attempt::read(state, &bin(&new)).unwrap().unwrap();
        assert!(restarted.begin(state).is_err());
        let lock = File::open(store.join("update.lock")).unwrap();
        lock.lock().unwrap();
        // A sibling test can fork while we hold the lock. Keep a duplicate
        // open just as that child would until exec, even after drop(lock).
        let _inherited = lock.try_clone().unwrap();
        assert_eq!(
            restarted.restore().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        lock.unlock().unwrap();
        drop(lock);
        assert_eq!(restarted.restore().unwrap(), bin(&old));
        assert_eq!(store.join("current").canonicalize().unwrap(), old);
        assert!(restarted.restore().is_err());
        let rejected: PathBuf =
            serde_json::from_reader(File::open(store.join("host-start-failed.json")).unwrap())
                .unwrap();
        assert_eq!(rejected, new);
        Attempt::ready(state).unwrap();
        assert!(Attempt::read(state, &bin(&new)).unwrap().is_none());
    }
}
