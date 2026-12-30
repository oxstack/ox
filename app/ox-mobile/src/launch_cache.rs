//! What Home last showed for each paired host, so a cold start can paint it
//! before the host answers.
//!
//! One private file per pairing (`launch-cache-<pairing>.json`, mode 0600,
//! next to the credentials and drafts) holds the host's project directory and
//! its recent activity: the saved session history merged with the catalog
//! rows that were live then. It is only a picture of the last visit. Home
//! marks it as saved until the host's own replies replace it, and nothing is
//! sent to the host from it.
//!
//! The file records the credential identity and the host address it was read
//! from. A file for another credential or address, an unknown version, or one
//! that does not parse is ignored and removed. Unpairing, a revoked device and
//! a storage reset delete it.

use ox_desk_core::{
    host_protocol::{Project, ProjectCheckout, Scope, SessionView},
    runtime::Route,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

struct DigestWriter(Sha256);

impl io::Write for DigestWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type SavedDigestCache = HashMap<PathBuf, ([u8; 32], [u8; 32])>;

/// Remembers `(raw_digest, saved_digest)` for each launch-cache file written or
/// loaded in this process so unchanged saves skip re-reading up to 16 MiB from disk.
static LAST_SAVED: OnceLock<Mutex<SavedDigestCache>> = OnceLock::new();

fn last_saved() -> &'static Mutex<SavedDigestCache> {
    LAST_SAVED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The file format. A file of any other version is ignored and removed.
pub(crate) const VERSION: u32 = 1;
const PREFIX: &str = "launch-cache-";
const SUFFIX: &str = ".json";
/// A larger file is not read. Home's activity for a busy host stays well
/// under this once the worker results are left out.
const MAX_FILE_BYTES: u64 = 16 << 20;

/// What the host offers for defined projects, as `defined_projects::Support`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedSupport {
    pub projects: bool,
    pub worker_rules: bool,
    pub scratch: bool,
    pub repair: bool,
    pub new_thread_route: bool,
    pub worktrees: bool,
    pub create_folder: bool,
}

/// The host's project directory, as `remote::Directory`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedDirectory {
    pub projects: Vec<PathBuf>,
    pub checkouts: Vec<ProjectCheckout>,
    pub routes: Vec<Route>,
    pub host_name: Option<String>,
    pub support: SavedSupport,
    pub routines: bool,
    pub routine_gates: bool,
    pub defined: Option<Vec<Project>>,
    pub projects_error: Option<String>,
    pub projects_revision: Option<u64>,
    pub new_thread_route: Option<Route>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LaunchCache {
    version: u32,
    identity: String,
    origin: String,
    /// When the host last answered with this, in milliseconds since the epoch.
    pub saved_at: i64,
    pub directory: SavedDirectory,
    pub activity: Vec<(Scope, SessionView)>,
}

impl LaunchCache {
    /// Home's state for this credential at this address. `live` rows are the
    /// catalog's: they are kept as plain history rows, without the running or
    /// waiting state they had, because that state is only true while live.
    pub(crate) fn new(
        identity: &str,
        origin: &str,
        saved_at: i64,
        directory: SavedDirectory,
        history: &[(Scope, SessionView)],
        live: Vec<(Scope, SessionView)>,
    ) -> Self {
        let mut activity: Vec<(Scope, SessionView)> = Vec::with_capacity(history.len());
        let mut index = std::collections::HashMap::new();
        for (scope, mut row) in
            history
                .iter()
                .cloned()
                .chain(live.into_iter().map(|(scope, mut row)| {
                    row.status = "idle".into();
                    (scope, row)
                }))
        {
            slim(&mut row);
            match index.entry((scope.clone(), row.id.clone())) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(activity.len());
                    activity.push((scope, row));
                }
                std::collections::hash_map::Entry::Occupied(entry) => {
                    let kept = &mut activity[*entry.get()].1;
                    if row.updated_at >= kept.updated_at {
                        *kept = row;
                    }
                }
            }
        }
        Self {
            version: VERSION,
            identity: identity.to_owned(),
            origin: origin.to_owned(),
            saved_at,
            directory,
            activity,
        }
    }

    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn load(pairing: &str, identity: &str, origin: &str) -> Option<Self> {
        Self::load_in(
            &crate::storage::directory().ok()?,
            pairing,
            identity,
            origin,
        )
    }

    fn load_in(directory: &Path, pairing: &str, identity: &str, origin: &str) -> Option<Self> {
        let path = directory.join(file_name(pairing)?);
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(_) => return None,
        };
        let readable = file
            .metadata()
            .is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
        let cache = readable
            .then(|| serde_json::from_reader::<_, Self>(io::BufReader::new(file)).ok())
            .flatten()
            .filter(|cache| {
                cache.version == VERSION && cache.identity == identity && cache.origin == origin
            });
        if let Some(loaded) = &cache
            && let Ok(digest) = loaded.content_digest()
            && let Ok(mut guard) = last_saved().lock()
        {
            guard.insert(path.clone(), (digest, digest));
        } else if cache.is_none() {
            // Not this credential's, not this format, or damaged: no use to anyone.
            let _ = remove(&path);
        }
        cache
    }

    fn content_digest(&self) -> io::Result<[u8; 32]> {
        let mut writer = DigestWriter(Sha256::new());
        serde_json::to_writer(
            &mut writer,
            &(
                &self.identity,
                &self.origin,
                &self.directory,
                &self.activity,
            ),
        )
        .map_err(io::Error::other)?;
        Ok(writer.0.finalize().into())
    }

    /// Save this for the next launch while `paired` says the pairing still
    /// exists. A pairing removed while the file was being written takes the
    /// file with it.
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn save(&self, pairing: &str, paired: impl Fn() -> bool) -> io::Result<()> {
        if !paired() {
            return Ok(());
        }
        let directory = crate::storage::directory()?;
        let Some(path) = self.save_in(&directory, pairing)? else {
            return Ok(());
        };
        if let Err(error) = crate::storage::protect(&path) {
            let _ = remove(&path);
            return Err(error);
        }
        if !paired() {
            let _ = remove(&path);
        }
        Ok(())
    }

    /// Write the file unless it already says the same. Returns where it was
    /// written, or `None` when nothing changed. A Home too large to be read
    /// back keeps its newest activity.
    fn save_in(&self, directory: &Path, pairing: &str) -> io::Result<Option<PathBuf>> {
        let path = directory.join(file_name(pairing).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "The pairing reference is not a local pairing identifier.",
            )
        })?);
        let raw_digest = self.content_digest()?;
        if path.exists() {
            if let Ok(guard) = last_saved().lock()
                && let Some(&(cached_raw, cached_saved)) = guard.get(&path)
                && (cached_raw == raw_digest || cached_saved == raw_digest)
            {
                return Ok(None);
            }
            // Cache miss on an existing file (e.g. written externally): fall back
            // once to reading disk so unchanged content is still not rewritten.
            if let Some(saved) = Self::load_in(directory, pairing, &self.identity, &self.origin)
                && saved.directory == self.directory
                && saved.activity == self.activity
            {
                return Ok(None);
            }
        }
        let mut fitted = std::borrow::Cow::Borrowed(self);
        let mut encoded = serde_json::to_vec(fitted.as_ref())?;
        while encoded.len() as u64 > MAX_FILE_BYTES {
            let cache = fitted.to_mut();
            if cache.activity.is_empty() {
                return Err(io::Error::other("Home is too large to save."));
            }
            cache
                .activity
                .sort_by_key(|(_, row)| std::cmp::Reverse(row.updated_at));
            cache.activity.truncate(cache.activity.len() * 3 / 4);
            encoded = serde_json::to_vec(cache)?;
        }
        let saved_digest = match &fitted {
            std::borrow::Cow::Borrowed(_) => raw_digest,
            std::borrow::Cow::Owned(cache) => cache.content_digest()?,
        };
        if path.exists()
            && let Ok(mut guard) = last_saved().lock()
            && guard
                .get(&path)
                .is_some_and(|&(_, cached_saved)| cached_saved == saved_digest)
        {
            guard.insert(path, (raw_digest, saved_digest));
            return Ok(None);
        }
        // Written to a temporary file, which is private to this user (mode
        // 0600), and renamed into place.
        ox_desk_core::state_file::write_bytes(&path, &encoded)?;
        if let Ok(mut guard) = last_saved().lock() {
            guard.insert(path.clone(), (raw_digest, saved_digest));
        }
        Ok(Some(path))
    }
}

/// How one of the host's replies stands since launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Waiting,
    Arrived,
    Failed,
}

/// The line under the host bar while Home shows the saved copy.
pub(crate) fn note(age: &str, directory: Reply, history: Reply) -> String {
    let state = match (directory, history) {
        (Reply::Waiting, _) | (_, Reply::Waiting) => "Updating…",
        (Reply::Failed, _) => "The host has not answered.",
        (Reply::Arrived, _) => "Activity did not load from the host.",
    };
    format!("From your last visit, {age}. {state}")
}

/// The history read launch starts beside the directory read. The directory's
/// arrival reads the history only when that read did not already, or failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LaunchHistory {
    #[default]
    None,
    Reading,
    Read,
}

impl LaunchHistory {
    pub(crate) fn started(&mut self) {
        *self = Self::Reading;
    }

    /// A history read finished. Only the launch's own read, still waiting
    /// for the directory, can spare the directory's arrival a second read;
    /// any other read leaves later refreshes reading history as before.
    pub(crate) fn finished(&mut self, read: bool) {
        if *self == Self::Reading {
            *self = if read { Self::Read } else { Self::None };
        }
    }

    /// The directory arrived: whether the history must be read now. Only the
    /// first arrival after launch is answered by the launch's read.
    pub(crate) fn directory_arrived(&mut self) -> bool {
        std::mem::take(self) == Self::None
    }
}

/// Forget what Home showed for one pairing.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn clear_pairing(pairing: &str) {
    if let Ok(directory) = crate::storage::directory() {
        clear_pairing_in(&directory, pairing);
    }
}

fn clear_pairing_in(directory: &Path, pairing: &str) {
    if let Some(name) = file_name(pairing) {
        let _ = remove(&directory.join(name));
    }
}

/// Forget what Home showed for every pairing. Only names this module writes
/// are touched.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn clear_all() {
    if let Ok(directory) = crate::storage::directory() {
        clear_all_in(&directory);
    }
}

fn clear_all_in(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let pairing = name
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.strip_suffix(SUFFIX));
        if pairing.is_some_and(pairing_is_valid) {
            let _ = remove(&entry.path());
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    if let Ok(mut guard) = last_saved().lock() {
        guard.remove(path);
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Pairing references are 32 lowercase hexadecimal digits; anything else
/// never becomes a path.
fn pairing_is_valid(pairing: &str) -> bool {
    pairing.len() == 32
        && pairing
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn file_name(pairing: &str) -> Option<String> {
    pairing_is_valid(pairing).then(|| format!("{PREFIX}{pairing}{SUFFIX}"))
}

/// Leave out what Home never shows and that makes a catalog row large: the
/// text of each worker's last result.
fn slim(row: &mut SessionView) {
    if let Some(marks) = row
        .detail
        .get_mut("worker_marks")
        .and_then(|marks| marks.as_object_mut())
    {
        for mark in marks.values_mut() {
            if let Some(mark) = mark.as_object_mut() {
                mark.remove("result");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn row(id: &str, status: &str, updated_at: i64) -> SessionView {
        SessionView {
            id: id.into(),
            title: format!("Thread {id}"),
            parent: None,
            status: status.into(),
            updated_at,
            capabilities: Vec::new(),
            detail: json!({
                "origin": {"relation": "worker"},
                "worker_marks": {"last": {"at": 5, "result": "x".repeat(10_000)}},
            }),
        }
    }

    fn directory() -> SavedDirectory {
        SavedDirectory {
            projects: vec!["/work/ox".into()],
            host_name: Some("Studio".into()),
            support: SavedSupport {
                projects: true,
                scratch: true,
                ..Default::default()
            },
            routines: true,
            defined: Some(Vec::new()),
            projects_revision: Some(4),
            ..Default::default()
        }
    }

    #[test]
    fn home_is_saved_privately_and_read_back_for_the_same_credential_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let cache = LaunchCache::new(
            "phone-1",
            "iroh://host",
            1_000,
            directory(),
            &[(scope("/work/ox"), row("saved", "idle", 1))],
            vec![(scope("/work/ox"), row("live", "running", 2))],
        );
        let path = cache.save_in(dir.path(), A).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            LaunchCache::load_in(dir.path(), A, "phone-1", "iroh://host"),
            Some(cache.clone())
        );
        // No other pairing's file, and nothing left behind by the write.
        assert_eq!(
            LaunchCache::load_in(dir.path(), B, "phone-1", "iroh://host"),
            None
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        // Another credential for the same pairing, or the same pairing at
        // another address, gets nothing, and the file goes.
        assert_eq!(
            LaunchCache::load_in(dir.path(), A, "phone-2", "iroh://host"),
            None
        );
        assert!(!path.exists());
        cache.save_in(dir.path(), A).unwrap().unwrap();
        assert_eq!(
            LaunchCache::load_in(dir.path(), A, "phone-1", "iroh://other"),
            None
        );
        assert!(!path.exists());

        // A pairing reference is never a path.
        assert!(cache.save_in(dir.path(), "../x").is_err());
    }

    #[test]
    fn an_unknown_version_or_a_damaged_file_is_ignored_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &[], Vec::new());
        let path = cache.save_in(dir.path(), A).unwrap().unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["version"] = json!(VERSION + 1);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            LaunchCache::load_in(dir.path(), A, "phone", "iroh://host"),
            None
        );
        assert!(!path.exists());
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(
            LaunchCache::load_in(dir.path(), A, "phone", "iroh://host"),
            None
        );
        assert!(!path.exists());
    }

    #[test]
    fn live_rows_are_kept_as_history_without_their_live_state_or_worker_results() {
        let history = [
            (scope("/work/ox"), row("a", "idle", 5)),
            (scope("/work/ox"), row("b", "idle", 1)),
        ];
        let live = vec![
            // Newer than its saved row: the live title wins, not its status.
            (scope("/work/ox"), row("b", "running", 9)),
            (scope("/work/notes"), row("c", "waiting", 3)),
        ];
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &history, live);
        let rows: Vec<_> = cache
            .activity
            .iter()
            .map(|(scope, row)| {
                (
                    scope.project.clone(),
                    row.id.as_str(),
                    row.status.as_str(),
                    row.updated_at,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (PathBuf::from("/work/ox"), "a", "idle", 5),
                (PathBuf::from("/work/ox"), "b", "idle", 9),
                (PathBuf::from("/work/notes"), "c", "idle", 3),
            ]
        );
        for (_, row) in &cache.activity {
            assert_eq!(row.detail["origin"]["relation"], "worker");
            assert_eq!(row.detail["worker_marks"]["last"], json!({"at": 5}));
        }
    }

    #[test]
    fn unpairing_one_host_keeps_the_others_and_a_reset_removes_them_all() {
        let dir = tempfile::tempdir().unwrap();
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &[], Vec::new());
        let a = cache.save_in(dir.path(), A).unwrap().unwrap();
        let b = cache.save_in(dir.path(), B).unwrap().unwrap();
        let unrelated = dir.path().join("credentials.json");
        fs::write(&unrelated, b"{}").unwrap();
        clear_pairing_in(dir.path(), A);
        assert!(!a.exists() && b.exists());
        clear_all_in(dir.path());
        assert!(!b.exists() && unrelated.exists());
    }

    /// The first paint from a saved Home waits only for this local read, not
    /// for the dial, the session socket, Hello and the host's replies. A host
    /// with a large history (2,000 rows whose worker results were left out)
    /// stays well under a megabyte.
    #[test]
    fn a_large_saved_home_reads_back_quickly() {
        let dir = tempfile::tempdir().unwrap();
        let history: Vec<_> = (0..2000)
            .map(|i| {
                (
                    scope(&format!("/work/p{}", i % 40)),
                    row(&format!("t{i}"), "idle", i),
                )
            })
            .collect();
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &history, Vec::new());
        let path = cache.save_in(dir.path(), A).unwrap().unwrap();
        let bytes = fs::metadata(&path).unwrap().len();
        let started = std::time::Instant::now();
        let read = LaunchCache::load_in(dir.path(), A, "phone", "iroh://host").unwrap();
        let took = started.elapsed();
        assert_eq!(read.activity.len(), 2000);
        eprintln!("saved Home: {bytes} bytes, read in {took:?}");
        assert!(bytes < 1 << 20, "{bytes}");
    }

    #[test]
    fn an_unchanged_home_is_not_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let history = [(scope("/work/ox"), row("a", "idle", 1))];
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &history, Vec::new());
        assert!(cache.save_in(dir.path(), A).unwrap().is_some());
        // Only the time differs.
        let later = LaunchCache::new("phone", "iroh://host", 2, directory(), &history, Vec::new());
        assert!(later.save_in(dir.path(), A).unwrap().is_none());
        let changed = LaunchCache::new(
            "phone",
            "iroh://host",
            3,
            directory(),
            &[(scope("/work/ox"), row("a", "idle", 4))],
            Vec::new(),
        );
        assert!(changed.save_in(dir.path(), A).unwrap().is_some());
        // Removing the file on disk invalidates the in-memory digest cache.
        fs::remove_file(dir.path().join(file_name(A).unwrap())).unwrap();
        assert!(changed.save_in(dir.path(), A).unwrap().is_some());
    }

    #[test]
    fn a_home_too_large_to_read_back_keeps_its_newest_activity() {
        let dir = tempfile::tempdir().unwrap();
        let mut big = row("x", "idle", 0);
        big.detail = json!({"note": "y".repeat(1 << 20)});
        let history: Vec<_> = (0..24)
            .map(|i| {
                let mut row = big.clone();
                row.id = format!("t{i}");
                row.updated_at = i;
                (scope("/work/ox"), row)
            })
            .collect();
        let cache = LaunchCache::new("phone", "iroh://host", 1, directory(), &history, Vec::new());
        let path = cache.save_in(dir.path(), A).unwrap().unwrap();
        assert!(fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES);
        let read = LaunchCache::load_in(dir.path(), A, "phone", "iroh://host").unwrap();
        assert!(!read.activity.is_empty() && read.activity.len() < 24);
        assert!(read.activity.iter().any(|(_, row)| row.id == "t23"));
        assert!(!read.activity.iter().any(|(_, row)| row.id == "t0"));
    }

    #[test]
    fn the_saved_line_says_which_reply_is_missing() {
        use Reply::*;
        let line = |directory, history| note("5 min ago", directory, history);
        assert_eq!(
            line(Waiting, Waiting),
            "From your last visit, 5 min ago. Updating…"
        );
        assert_eq!(
            line(Arrived, Waiting),
            "From your last visit, 5 min ago. Updating…"
        );
        assert_eq!(
            line(Failed, Waiting),
            "From your last visit, 5 min ago. Updating…"
        );
        assert_eq!(
            line(Failed, Failed),
            "From your last visit, 5 min ago. The host has not answered."
        );
        assert_eq!(
            line(Arrived, Failed),
            "From your last visit, 5 min ago. Activity did not load from the host."
        );
    }

    #[test]
    fn a_failed_launch_history_read_is_retried_when_the_directory_arrives() {
        // Both reads fail on a bad network, then a refresh brings the directory.
        let mut history = LaunchHistory::default();
        history.started();
        history.finished(false);
        assert!(history.directory_arrived());

        // The launch's read is still running or has succeeded: not again.
        let mut history = LaunchHistory::default();
        history.started();
        assert!(!history.directory_arrived());
        // A later refresh reads it again, as every refresh did.
        assert!(history.directory_arrived());

        // The launch's read finishing after the directory arrived, and any
        // later read, leave every later refresh reading history again.
        history.finished(true);
        assert!(history.directory_arrived());
        history.finished(true);
        assert!(history.directory_arrived());

        // The launch's read succeeding before the directory arrives spares
        // that one arrival only.
        let mut history = LaunchHistory::default();
        history.started();
        history.finished(true);
        assert!(!history.directory_arrived());
        history.finished(true);
        assert!(history.directory_arrived());
        let mut history = LaunchHistory::default();
        history.started();
        history.finished(true);
        assert!(!history.directory_arrived());
        assert!(history.directory_arrived());

        // Without a launch read, every arrival reads the history.
        let mut history = LaunchHistory::default();
        assert!(history.directory_arrived());
        assert!(history.directory_arrived());
    }
}
