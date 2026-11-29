//! The phone's local Android approval-alert opt-in.
//!
//! This is deliberately separate from the paired host's enrollment. The
//! record binds one boolean and a monotonic generation to the exact local
//! pairing id, so a stored preference for an earlier pairing is never read by
//! a later one. It carries no secret and no host-supplied content.
//!
//! Only the opt-in Firebase pilot compiles this module. The normal Android
//! build and the iPhone build never see it, and importing it starts nothing.
#![allow(dead_code)] // Some helpers exist for the settings UI and its tests.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// A record longer than this is not one this module wrote.
pub(crate) const MAX_RECORD_BYTES: usize = 512;
const HEADER: &str = "ox-approval-alerts-v1";
const FILE_NAME: &str = "approval-alerts.record";

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Record the app-private directory once, at Android start-up.
pub(crate) fn initialize(directory: Option<PathBuf>) {
    if let Some(directory) = directory {
        let _ = DIRECTORY.set(directory);
    }
}

fn path() -> io::Result<PathBuf> {
    DIRECTORY
        .get()
        .map(|directory| directory.join(FILE_NAME))
        .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
}

/// The fixed status a signed native-push host action can answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostStatus {
    /// No usable approval relay configuration on the host.
    NotConfigured,
    /// This phone has no enrollment, or its revocation is still pending.
    Disabled,
    /// A registration or rotation is waiting for the relay.
    Pending,
    /// The relay confirmed the current provider and routing token.
    Enabled,
}

/// The pairing and lifecycle generation one asynchronous callback belongs to.
///
/// A callback is accepted only while both still match the active state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    binding: String,
    generation: u64,
}

impl Attempt {
    pub(crate) fn new(binding: String, generation: u64) -> Self {
        Self {
            binding,
            generation,
        }
    }

    pub(crate) fn matches(&self, binding: &str, generation: u64) -> bool {
        self.binding == binding && self.generation == generation
    }
}

/// One saved preference for a particular pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Intent {
    pub(crate) generation: u64,
    pub(crate) on: bool,
}

impl Intent {
    /// Load this pairing's preference. A record written for another pairing is
    /// stale and reads as no preference.
    pub(crate) fn load(pairing: &str) -> io::Result<Option<Self>> {
        Self::load_at(&path()?, pairing)
    }

    /// Replace this pairing's preference atomically.
    pub(crate) fn save(&self, pairing: &str) -> io::Result<()> {
        self.save_at(&path()?, pairing)
    }

    pub(crate) fn clear() -> io::Result<()> {
        clear_at(&path()?)
    }

    fn load_at(path: &Path, pairing: &str) -> io::Result<Option<Self>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::with_capacity(MAX_RECORD_BYTES);
        std::io::Read::by_ref(&mut file)
            .take(MAX_RECORD_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(io::Error::other(
                "The saved approval alert preference is too large.",
            ));
        }
        decode(&bytes, pairing)
    }

    fn save_at(&self, path: &Path, pairing: &str) -> io::Result<()> {
        if !valid_pairing(pairing) {
            return Err(io::Error::other(
                "The local pairing identifier for approval alerts is invalid.",
            ));
        }
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("Invalid approval alert storage path."))?;
        fs::create_dir_all(directory)?;
        let temp = directory.join(format!(
            ".{FILE_NAME}.{}.{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let record = encode(pairing, *self);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(record.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            // The rename is the commit. A directory sync failure leaves the
            // previous or the new complete record, never a partial one.
            if let Ok(directory) = File::open(directory) {
                let _ = directory.sync_all();
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn clear_at(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The next lifecycle generation. Zero is the starting point and never a
/// generation a pending task may still hold.
pub(crate) fn next_generation(current: u64) -> u64 {
    current.checked_add(1).unwrap_or(1)
}

fn encode(pairing: &str, intent: Intent) -> String {
    format!(
        "{HEADER}\npairing={pairing}\ngeneration={}\non={}\n",
        intent.generation,
        u8::from(intent.on)
    )
}

fn decode(bytes: &[u8], pairing: &str) -> io::Result<Option<Intent>> {
    let invalid = || io::Error::other("The saved approval alert preference could not be read.");
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(invalid());
    }
    let saved_pairing = lines
        .next()
        .and_then(|line| line.strip_prefix("pairing="))
        .ok_or_else(invalid)?;
    let generation = lines
        .next()
        .and_then(|line| line.strip_prefix("generation="))
        .ok_or_else(invalid)?;
    let on = lines
        .next()
        .and_then(|line| line.strip_prefix("on="))
        .ok_or_else(invalid)?;
    if lines.next().is_some() {
        return Err(invalid());
    }
    let generation = generation.parse::<u64>().map_err(|_| invalid())?;
    let on = match on {
        "0" => false,
        "1" => true,
        _ => return Err(invalid()),
    };
    if !valid_pairing(saved_pairing) {
        return Err(invalid());
    }
    if saved_pairing != pairing {
        return Ok(None);
    }
    Ok(Some(Intent { generation, on }))
}

fn valid_pairing(pairing: &str) -> bool {
    (1..=64).contains(&pairing.len())
        && pairing
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    const PAIRING: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ox-android-alerts-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join(FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_preference_round_trips_with_its_generation() {
        let dir = TempDir::new();
        let path = dir.file();
        Intent {
            generation: 7,
            on: true,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        assert_eq!(
            Intent::load_at(&path, PAIRING).unwrap(),
            Some(Intent {
                generation: 7,
                on: true
            })
        );
        Intent {
            generation: 8,
            on: false,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        assert_eq!(
            Intent::load_at(&path, PAIRING).unwrap(),
            Some(Intent {
                generation: 8,
                on: false
            })
        );
    }

    #[test]
    fn an_invalid_pairing_id_is_never_saved() {
        let dir = TempDir::new();
        let path = dir.file();
        assert!(
            Intent {
                generation: 1,
                on: true
            }
            .save_at(&path, "not a pairing id")
            .is_err()
        );
        assert!(!path.exists());
    }

    #[test]
    fn another_pairing_never_reads_the_saved_preference() {
        let dir = TempDir::new();
        let path = dir.file();
        Intent {
            generation: 3,
            on: true,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        assert_eq!(Intent::load_at(&path, OTHER).unwrap(), None);
        // Reading the stale record must not rewrite or remove it.
        assert_eq!(
            Intent::load_at(&path, PAIRING).unwrap(),
            Some(Intent {
                generation: 3,
                on: true
            })
        );
    }

    #[test]
    fn malformed_or_oversized_records_are_refused() {
        let dir = TempDir::new();
        let path = dir.file();
        for record in [
            "not a record".to_string(),
            format!("{HEADER}\npairing={PAIRING}\ngeneration=1\non=2\n"),
            format!("{HEADER}\npairing={PAIRING}\ngeneration=x\non=1\n"),
            format!("{HEADER}\npairing=not-hex\ngeneration=1\non=1\n"),
            format!("{HEADER}\npairing={PAIRING}\ngeneration=1\non=1\nextra\n"),
        ] {
            fs::write(&path, record).unwrap();
            assert!(Intent::load_at(&path, PAIRING).is_err());
        }
        fs::write(&path, "x".repeat(MAX_RECORD_BYTES + 1)).unwrap();
        assert!(Intent::load_at(&path, PAIRING).is_err());
    }

    #[test]
    fn replacing_a_record_leaves_no_partial_file() {
        let dir = TempDir::new();
        let path = dir.file();
        Intent {
            generation: 1,
            on: true,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        Intent {
            generation: 2,
            on: false,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        let entries: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![FILE_NAME]);
        assert_eq!(
            Intent::load_at(&path, PAIRING).unwrap(),
            Some(Intent {
                generation: 2,
                on: false
            })
        );
    }

    #[test]
    fn clearing_is_idempotent() {
        let dir = TempDir::new();
        let path = dir.file();
        clear_at(&path).unwrap();
        Intent {
            generation: 1,
            on: true,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        clear_at(&path).unwrap();
        assert_eq!(Intent::load_at(&path, PAIRING).unwrap(), None);
        clear_at(&path).unwrap();
    }

    #[test]
    fn generations_advance_and_never_reuse_zero_after_overflow() {
        assert_eq!(next_generation(0), 1);
        assert_eq!(next_generation(41), 42);
        assert_eq!(next_generation(u64::MAX), 1);
    }

    #[test]
    fn a_callback_matches_only_its_own_pairing_and_generation() {
        let attempt = Attempt::new(PAIRING.to_owned(), 4);
        assert!(attempt.matches(PAIRING, 4));
        assert!(
            !attempt.matches(OTHER, 4),
            "a callback for another pairing must not enroll this host"
        );
        assert!(
            !attempt.matches(PAIRING, 5),
            "a callback from an earlier opt-in generation is stale"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_saved_record_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TempDir::new();
        let path = dir.file();
        Intent {
            generation: 1,
            on: true,
        }
        .save_at(&path, PAIRING)
        .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
