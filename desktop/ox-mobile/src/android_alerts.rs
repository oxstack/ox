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
const PAIRINGS_DIR: &str = "approval-alerts";

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Record the app-private directory once, at Android start-up.
pub(crate) fn initialize(directory: Option<PathBuf>) {
    if let Some(directory) = directory {
        let _ = DIRECTORY.set(directory);
    }
}

fn directory() -> io::Result<&'static Path> {
    DIRECTORY
        .get()
        .map(PathBuf::as_path)
        .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
}

fn pairing_path(root: &Path, pairing: &str) -> io::Result<PathBuf> {
    if !valid_pairing(pairing) {
        return Err(io::Error::other(
            "The local pairing identifier for approval alerts is invalid.",
        ));
    }
    Ok(root.join(PAIRINGS_DIR).join(format!("{pairing}.record")))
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

impl HostStatus {
    /// An enable can have reached the host even when the reply belongs to an
    /// older intent or the connection dropped. The previous Disabled status
    /// cannot settle the current opt-out.
    pub(crate) fn after_superseded_request(
        cached: Option<Self>,
        enabling: bool,
        alerts_on: bool,
    ) -> Option<Self> {
        if enabling && !alerts_on { None } else { cached }
    }
}

/// The paired host's optional typed session-alert opt-in, as this phone knows
/// it.
///
/// A host that predates the preference answers successfully without the key,
/// so [`Self::Unsupported`] is a definite answer and hides the control for
/// this lifecycle. [`Self::Unknown`] is a read that failed or has not run, so
/// only it may be retried. An explicit `false` is stored and shown as off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SessionAlerts {
    #[default]
    Unknown,
    Unsupported,
    Off,
    On,
}

impl SessionAlerts {
    pub(crate) fn from_reply(value: Option<bool>) -> Self {
        match value {
            Some(true) => Self::On,
            Some(false) => Self::Off,
            None => Self::Unsupported,
        }
    }

    /// Whether the host has the setting and the control belongs on the card.
    pub(crate) fn supported(self) -> bool {
        matches!(self, Self::Off | Self::On)
    }

    pub(crate) fn is_on(self) -> bool {
        self == Self::On
    }

    /// A failed or not-yet-issued read may be tried again; an old host's
    /// successful reply may not.
    pub(crate) fn needs_read(self) -> bool {
        self == Self::Unknown
    }
}

/// The pairing, lifecycle generation and monotonic operation one asynchronous
/// callback belongs to.
///
/// The operation id is allocated when the request starts and echoed back by
/// Java, so a completion is accepted only for the exact request that produced
/// it. Pairing and generation alone cannot distinguish a late completion from
/// an earlier request after the preference was toggled and back again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    binding: String,
    generation: u64,
    operation: u64,
}

impl Attempt {
    pub(crate) fn new(binding: String, generation: u64, operation: u64) -> Self {
        Self {
            binding,
            generation,
            operation,
        }
    }

    /// Match an enrollment-affecting completion: it must belong to this
    /// pairing, this lifecycle generation and this exact operation.
    pub(crate) fn matches(&self, binding: &str, generation: u64, operation: u64) -> bool {
        self.binding == binding && self.generation == generation && self.operation == operation
    }
}

/// Firebase registration is shared by the phone's saved hosts. Hold an
/// unregistration across host switches so a new registration waits for it.
#[derive(Default)]
pub(crate) struct InstallationCleanup(Option<u64>);

impl InstallationCleanup {
    pub(crate) fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn begin(&mut self, operation: u64) -> bool {
        if self.pending() {
            return false;
        }
        self.0 = Some(operation);
        true
    }

    pub(crate) fn finish(&mut self, operation: u64) -> bool {
        if self.0 != Some(operation) {
            return false;
        }
        self.0 = None;
        true
    }
}

/// How many times a host revocation is retried after the local opt-out.
pub(crate) const REVOCATION_RETRIES: u8 = 4;

/// The host revocation an opt-out still owes.
///
/// The local preference is written first. If the signed disable fails, the
/// app retries it a bounded number of times. The saved opt-out also drives
/// the next status check when this pairing is opened again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Revocation {
    pending: bool,
    retries_left: u8,
}

impl Revocation {
    /// Start owing a revocation.
    pub(crate) fn begin(&mut self) {
        self.pending = true;
        self.retries_left = REVOCATION_RETRIES;
    }

    pub(crate) fn is_pending(self) -> bool {
        self.pending
    }

    /// The host refused or could not be reached. Report whether another
    /// attempt remains.
    pub(crate) fn failed(&mut self) -> bool {
        if !self.pending || self.retries_left == 0 {
            return false;
        }
        self.retries_left -= 1;
        true
    }

    /// The host confirmed the revocation, or the opt-in replaced it.
    pub(crate) fn settled(&mut self) {
        *self = Self::default();
    }
}

/// One saved preference for a particular pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Intent {
    pub(crate) generation: u64,
    pub(crate) on: bool,
}

impl Intent {
    /// Read this pairing's record, migrating a matching older one in place.
    pub(crate) fn load(pairing: &str) -> io::Result<Option<Self>> {
        Self::load_for(directory()?, pairing)
    }

    pub(crate) fn save(&self, pairing: &str) -> io::Result<()> {
        let root = directory()?;
        self.save_at(&pairing_path(root, pairing)?, pairing)
    }

    pub(crate) fn clear(pairing: &str) -> io::Result<()> {
        Self::clear_for(directory()?, pairing)
    }

    /// Keep the installation registered if another pairing uses it. An
    /// unreadable record or a legacy record is also a reason to preserve it.
    pub(crate) fn may_unregister(pairing: &str) -> bool {
        matches!(
            directory().and_then(|root| Self::may_unregister_for(root, pairing)),
            Ok(true)
        )
    }

    fn load_for(root: &Path, pairing: &str) -> io::Result<Option<Self>> {
        let path = pairing_path(root, pairing)?;
        let stored = Self::load_at(&path, pairing)?;
        if stored.is_some() {
            return Ok(stored);
        }
        let legacy = root.join(FILE_NAME);
        let Some(intent) = Self::load_at(&legacy, pairing)? else {
            return Ok(None);
        };
        intent.save_at(&path, pairing)?;
        let _ = clear_at(&legacy);
        Ok(Some(intent))
    }

    fn clear_for(root: &Path, pairing: &str) -> io::Result<()> {
        clear_at(&pairing_path(root, pairing)?)?;
        let legacy = root.join(FILE_NAME);
        if matches!(Self::load_at(&legacy, pairing), Ok(Some(_))) {
            clear_at(&legacy)?;
        }
        Ok(())
    }

    fn may_unregister_for(root: &Path, pairing: &str) -> io::Result<bool> {
        if !valid_pairing(pairing) || root.join(FILE_NAME).try_exists()? {
            return Ok(false);
        }
        let files = match fs::read_dir(root.join(PAIRINGS_DIR)) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        for file in files {
            let file = file?;
            let name = file.file_name();
            let Some(other) = name.to_str().and_then(|name| name.strip_suffix(".record")) else {
                continue;
            };
            if other == pairing || !valid_pairing(other) {
                continue;
            }
            if !matches!(
                Self::load_at(&file.path(), other)?,
                Some(Self { on: false, .. })
            ) {
                return Ok(false);
            }
        }
        Ok(true)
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

    #[test]
    fn a_superseded_enable_invalidates_the_preceding_disabled_status() {
        let before_enable = Some(HostStatus::Disabled);
        assert_eq!(
            HostStatus::after_superseded_request(before_enable, true, false),
            None
        );
        assert_eq!(
            HostStatus::after_superseded_request(before_enable, true, true),
            before_enable
        );
        assert_eq!(
            HostStatus::after_superseded_request(before_enable, false, false),
            before_enable
        );
    }

    #[test]
    fn an_old_host_hides_session_alerts_but_an_explicit_false_stays_supported_off() {
        assert_eq!(SessionAlerts::from_reply(None), SessionAlerts::Unsupported);
        assert!(!SessionAlerts::Unsupported.supported());
        assert!(!SessionAlerts::Unsupported.needs_read());

        assert_eq!(SessionAlerts::from_reply(Some(false)), SessionAlerts::Off);
        assert!(SessionAlerts::Off.supported());
        assert!(!SessionAlerts::Off.is_on());
        assert!(!SessionAlerts::Off.needs_read());

        assert_eq!(SessionAlerts::from_reply(Some(true)), SessionAlerts::On);
        assert!(SessionAlerts::On.supported());
        assert!(SessionAlerts::On.is_on());

        assert!(SessionAlerts::Unknown.needs_read());
        assert!(!SessionAlerts::Unknown.supported());
    }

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
    fn the_legacy_record_migrates_only_to_its_matching_pairing() {
        let root = TempDir::new();
        let original = Intent {
            generation: 7,
            on: true,
        };
        original.save_at(&root.file(), PAIRING).unwrap();
        assert_eq!(Intent::load_for(&root.0, OTHER).unwrap(), None);
        assert!(root.file().exists());
        assert_eq!(Intent::load_for(&root.0, PAIRING).unwrap(), Some(original));
        assert!(!root.file().exists());
        assert_eq!(Intent::load_for(&root.0, PAIRING).unwrap(), Some(original));
        assert!(pairing_path(&root.0, "../escape").is_err());
    }

    #[test]
    fn turning_off_one_pairing_keeps_the_other_opt_in_and_firebase_registration() {
        let root = TempDir::new();
        let enabled = Intent {
            generation: 2,
            on: true,
        };
        let disabled = Intent {
            generation: 3,
            on: false,
        };
        enabled
            .save_at(&pairing_path(&root.0, OTHER).unwrap(), OTHER)
            .unwrap();
        disabled
            .save_at(&pairing_path(&root.0, PAIRING).unwrap(), PAIRING)
            .unwrap();
        assert!(!Intent::may_unregister_for(&root.0, PAIRING).unwrap());

        Intent::clear_for(&root.0, PAIRING).unwrap();
        assert_eq!(Intent::load_for(&root.0, PAIRING).unwrap(), None);
        assert_eq!(Intent::load_for(&root.0, OTHER).unwrap(), Some(enabled));
        assert!(!Intent::may_unregister_for(&root.0, PAIRING).unwrap());

        disabled
            .save_at(&pairing_path(&root.0, OTHER).unwrap(), OTHER)
            .unwrap();
        assert!(Intent::may_unregister_for(&root.0, PAIRING).unwrap());
    }

    #[test]
    fn clearing_a_pairing_does_not_delete_another_pairings_legacy_record() {
        let root = TempDir::new();
        let original = Intent {
            generation: 4,
            on: true,
        };
        original.save_at(&root.file(), OTHER).unwrap();
        assert!(!Intent::may_unregister_for(&root.0, PAIRING).unwrap());
        Intent::clear_for(&root.0, PAIRING).unwrap();
        assert_eq!(Intent::load_for(&root.0, OTHER).unwrap(), Some(original));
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
    fn a_callback_matches_only_its_own_pairing_generation_and_operation() {
        let attempt = Attempt::new(PAIRING.to_owned(), 4, 7);
        assert!(attempt.matches(PAIRING, 4, 7));
        assert!(
            !attempt.matches(OTHER, 4, 7),
            "a callback for another pairing must not enroll this host"
        );
        assert!(
            !attempt.matches(PAIRING, 5, 7),
            "a callback from an earlier opt-in generation is stale"
        );
        assert!(
            !attempt.matches(PAIRING, 4, 6),
            "a completion from an earlier operation is stale"
        );
        assert!(
            !attempt.matches(PAIRING, 4, 8),
            "a completion from a later operation does not belong to this attempt"
        );
    }

    #[test]
    fn shared_installation_cleanup_waits_for_the_exact_operation() {
        let mut cleanup = InstallationCleanup::default();
        assert!(!cleanup.pending());
        assert!(cleanup.begin(12));
        assert!(!cleanup.begin(13));
        assert!(!cleanup.finish(13));
        assert!(cleanup.pending());
        assert!(cleanup.finish(12));
        assert!(!cleanup.pending());
        assert!(!cleanup.finish(12));
    }

    #[test]
    fn a_host_revocation_is_retried_a_bounded_number_of_times() {
        let mut revocation = Revocation::default();
        assert!(!revocation.is_pending());
        assert!(!revocation.failed(), "a settled revocation has no retry");

        revocation.begin();
        assert!(revocation.is_pending());
        for remaining in (0..REVOCATION_RETRIES).rev() {
            assert!(
                revocation.failed(),
                "a retry should be scheduled with {remaining} left"
            );
        }
        assert!(
            !revocation.failed(),
            "the retry budget is bounded and must run out"
        );
        assert!(
            revocation.is_pending(),
            "an exhausted retry budget still owes the host a revocation"
        );

        revocation.settled();
        assert!(!revocation.is_pending());
        assert!(!revocation.failed());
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
