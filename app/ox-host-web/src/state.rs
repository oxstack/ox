use crate::devices::{ClientIdentity, sort_by_last_used, valid_label};
use crate::{
    admin::{Device, DeviceClass, Grants, LegacyPairing, Pairing, Reply, Role},
    iroh_link::LOGIN,
    push::{Event, Preference, PreferenceEdit, PreferenceState, Preferences},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use p256::PublicKey;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

// The receiving move actor will use this alongside the signed worker transport.
#[allow(dead_code)]
pub(crate) mod move_admission;
#[allow(dead_code)]
pub(crate) mod move_staging;

/// A paired device that is not used for this long is forgotten.
pub(crate) const INACTIVE: i64 = 30 * 24 * 3600;
/// Lifetime of a single-use pairing invitation.
pub(crate) const PAIR_TTL: i64 = 300;
#[cfg(test)]
thread_local! {
    /// Tests pin the clock so expiry boundaries are checked exactly.
    pub(crate) static CLOCK: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}
pub(crate) fn now() -> i64 {
    #[cfg(test)]
    if let Some(t) = CLOCK.with(std::cell::Cell::get) {
        return t;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub(crate) fn random() -> String {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("OS random generator unavailable");
    B64.encode(bytes)
}
fn digest(s: &str) -> String {
    B64.encode(digest::digest(&digest::SHA256, s.as_bytes()).as_ref())
}
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Remote state directory must be owned by this user with mode 0700",
        ));
    }
    Ok(())
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Registered {
    /// Most recent activity in this process. Checkpointed with the registry
    /// at most once per minute unless other identity fields change.
    #[serde(skip)]
    last_seen: i64,
    #[serde(default)]
    terminal_generation: u64,
    pub device: Device,
    token_hash: String,
    key: String,
    #[serde(default, skip_serializing_if = "Preferences::is_default")]
    push_preferences: Preferences,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    approval_actions: bool,
    /// The iroh endpoint key the device last connected with, so the host can
    /// vouch for it at its relay's gate. Absent in older registries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    /// This host link came from an invitation that granted commands and no
    /// workers, so its worker grants are off because they were never given,
    /// not because the operator restricted them. Recorded at pairing and not
    /// inferred from the current grants: turning its commands off later
    /// must not make it read as a worker restriction for the same source.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    commands_only: bool,
}
impl Registered {
    fn last_used(&self) -> i64 {
        self.device.last_used.max(self.last_seen)
    }

    fn current(&self, expiry: Option<i64>) -> bool {
        self.device.class == DeviceClass::Host
            || expiry.is_none_or(|limit| self.last_used().saturating_add(limit) > now())
    }
}
// Older releases only read the operator registry. Keeping worker credentials
// separate also preserves them when an older host edits a phone registration.
#[derive(Default, PartialEq, Serialize, Deserialize)]
struct WorkerDisk {
    /// What the worker grants are bound to. Always the host key now; older
    /// releases also bound them to a Tailscale Serve origin.
    origin: Option<String>,
    devices: HashMap<String, Registered>,
}
/// The anchor older releases expect for worker grants made on the host key.
const WORKER_ANCHOR: &str = "iroh";
fn default_inactive_expiry() -> Option<i64> {
    Some(INACTIVE)
}
fn is_default_inactive_expiry(value: &Option<i64>) -> bool {
    *value == Some(INACTIVE)
}
const PAUSES: &str = "worker-pauses.json";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct PauseRecord {
    pause: crate::devices::HostPause,
    resume_launch: bool,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
struct StoredProjectCheck {
    #[serde(flatten)]
    rule: crate::devices::ProjectCheck,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Disk {
    /// Unused. Older releases require it to read this file.
    #[serde(default)]
    port: u16,
    devices: HashMap<String, Registered>,
    // Separate so an older registry writer keeps the resume schedule.
    #[serde(skip)]
    pauses: HashMap<String, PauseRecord>,
    /// The host answers on its own key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    iroh: bool,
    /// The host has answered on its key at some time. Unlike `iroh`, turning
    /// the key off does not clear it: worker hosts paired on the key stay
    /// registered for when it is turned on again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    iroh_known: bool,
    /// Devices dropped because they paired through Tailscale.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    legacy_tailscale: Vec<LegacyPairing>,
    /// Opt-in guardrail: require a preview confirmation before starting paired
    /// remote terminals. Off by default once a device holds terminal access.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    confirm_terminal_start: bool,
    /// Inactivity expiry for paired operator devices, in seconds.
    /// Defaults to 30 days (`Some(INACTIVE)`). Explicit `None` (`null` on disk)
    /// disables automatic expiry when configured by the operator.
    #[serde(
        default = "default_inactive_expiry",
        skip_serializing_if = "is_default_inactive_expiry"
    )]
    inactive_expiry_secs: Option<i64>,
}
impl Default for Disk {
    fn default() -> Self {
        Self {
            port: 0,
            devices: HashMap::new(),
            pauses: HashMap::new(),
            iroh: false,
            iroh_known: false,
            legacy_tailscale: Vec::new(),
            confirm_terminal_start: false,
            inactive_expiry_secs: Some(INACTIVE),
        }
    }
}
impl Disk {
    fn split(mut self) -> (Self, WorkerDisk) {
        self.pauses.clear();
        let (hosts, devices) = self
            .devices
            .into_iter()
            .partition(|(_, r)| r.device.class == DeviceClass::Host);
        self.devices = devices;
        let workers = WorkerDisk {
            origin: (self.iroh || self.iroh_known).then(|| WORKER_ANCHOR.to_owned()),
            devices: hosts,
        };
        (self, workers)
    }
}
pub(crate) fn read_registry<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
) -> io::Result<T> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0
                && meta.len() < 1024 * 1024 =>
        {
            Ok(serde_json::from_slice(&fs::read(path)?)?)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        _ => Err(io::Error::other(
            "Remote state has invalid permissions or size",
        )),
    }
}
pub(crate) fn write_registry_bytes(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|e| e.error)?;
    let dir_file = fs::File::open(dir)?;
    // SAFETY: `dir_file` is an open file descriptor owned by this scope.
    if unsafe { libc::fsync(dir_file.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub(crate) fn write_registry(dir: &Path, name: &str, data: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(data)?;
    write_registry_bytes(dir, name, &bytes)
}

/// Serialized registry file writes ready to be persisted on a blocking thread
/// without holding `State`'s mutex.
pub(crate) struct DiskWritePlan {
    dir: PathBuf,
    files: Vec<(&'static str, Vec<u8>)>,
}

impl DiskWritePlan {
    pub(crate) fn write_to_disk(self) -> io::Result<()> {
        for (name, bytes) in self.files {
            write_registry_bytes(&self.dir, name, &bytes)?;
        }
        Ok(())
    }
}

/// A prepared `Disk` mutation computed in memory under `State`'s mutex.
/// Callers take [`Self::take_plan`], run [`DiskWritePlan::write_to_disk`] on a
/// blocking thread with `State`'s mutex released, and then commit with
/// [`State::commit_update`].
pub(crate) struct StagedDiskWrite {
    plan: DiskWritePlan,
    next_disk: Disk,
    flushed_use: HashMap<String, (i64, ClientIdentity)>,
    base_last_seen: HashMap<String, i64>,
}

impl StagedDiskWrite {
    pub(crate) fn take_plan(&mut self) -> DiskWritePlan {
        DiskWritePlan {
            dir: self.plan.dir.clone(),
            files: std::mem::take(&mut self.plan.files),
        }
    }
}
#[derive(Clone)]
struct Invite {
    /// What the operator let this invitation's holder become.
    grants: Grants,
    /// The roles already redeemed. Each role is redeemed once.
    used: Grants,
    short_hash: String,
    issuer: Option<String>,
    expires: i64,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Connect,
    Settings,
    Terminal,
    Worker,
}
/// What one redemption asks to become: a device of `class`, or with
/// `DeviceClass::Host` and a `source`, a worker host link.
pub(crate) struct Enrollment<'a> {
    pub class: DeviceClass,
    pub source: Option<&'a str>,
    pub client: ClientIdentity,
}
impl Enrollment<'_> {
    fn role(&self) -> Role {
        if self.class == DeviceClass::Host {
            Role::Worker
        } else {
            Role::Device
        }
    }
}
impl From<DeviceClass> for Enrollment<'_> {
    fn from(class: DeviceClass) -> Self {
        Self {
            class,
            source: None,
            client: ClientIdentity::default(),
        }
    }
}

struct Challenge {
    client: ClientIdentity,
    id: String,
    purpose: Purpose,
    expires: i64,
}
pub(crate) struct State {
    dir: PathBuf,
    disk: Disk,
    /// The host's key address while its iroh listener runs.
    iroh: Option<String>,
    invites: HashMap<String, Invite>,
    /// A deliberate, short-lived window in which a device that reaches the
    /// host key may ask to pair without an invitation code.
    window: Option<Window>,
    pending: HashMap<String, Pending>,
    challenges: HashMap<String, Challenge>,
    pub changed: watch::Sender<u64>,
    /// Deferred `last_used` / `ClientIdentity` updates waiting to be flushed
    /// off the single-threaded Tokio reactor when `use_flush` is configured.
    pending_use: HashMap<String, ClientIdentity>,
    use_flush: Option<tokio::sync::mpsc::Sender<()>>,
    /// Serializes async prepare -> blocking fsync -> commit registry writes so
    /// concurrent writers never reorder on disk while `State`'s mutex stays free.
    persist_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone)]
struct Window {
    expires: i64,
    paired: u8,
}

impl Window {
    fn info(&self) -> crate::admin::PairingWindow {
        crate::admin::PairingWindow {
            expires_at: self.expires,
            paired: self.paired,
        }
    }
}

/// How many devices one window may admit before it closes itself.
const WINDOW_PAIRS: u8 = 8;
/// How long a device's request waits for the operator's decision.
const PENDING_TTL: i64 = 180;
/// How many requests one host will show at once.
const PENDING_MAX: usize = 8;

/// A pair request that the operator has not answered yet.
struct Pending {
    client: ClientIdentity,
    key: String,
    label: String,
    class: DeviceClass,
    source: Option<String>,
    expires: i64,
    /// The credential, once the operator accepted and before the device
    /// collected it.
    token: Option<String>,
    /// The registered device, from the acceptance until the credential is
    /// collected or the operator withdraws it.
    device: Option<String>,
}

impl Pending {
    fn reply(&self, id: &str) -> crate::admin::PendingPair {
        crate::admin::PendingPair {
            id: id.to_owned(),
            label: self.label.clone(),
            login: crate::iroh_link::LOGIN.to_owned(),
            class: self.class,
            role: if self.class == DeviceClass::Host {
                Role::Worker
            } else {
                Role::Device
            },
            expires_at: self.expires,
            approved: self.token.is_some(),
        }
    }
}

pub(crate) enum PollState {
    Pending,
    Approved(String),
    Unknown,
}

impl State {
    pub fn load(dir: &Path) -> io::Result<Self> {
        private_dir(dir)?;
        let mut disk: Disk = read_registry(&dir.join("remote.json"))?;
        disk.devices
            .retain(|_, r| r.device.class != DeviceClass::Host && r.device.worker.is_none());
        disk.pauses = read_registry(&dir.join(PAUSES))?;
        let workers: WorkerDisk = read_registry(&dir.join("incoming-worker-hosts.json"))?;
        disk.devices
            .extend(workers.devices.into_iter().filter(|(_, r)| {
                r.device.class == DeviceClass::Host
                    && r.device.worker.is_some()
                    && !r.device.terminal
            }));
        let mut state = Self {
            dir: dir.into(),
            disk,
            iroh: None,
            invites: HashMap::new(),
            window: None,
            pending: HashMap::new(),
            challenges: HashMap::new(),
            changed: watch::channel(0).0,
            pending_use: HashMap::new(),
            use_flush: None,
            persist_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        };
        // A device paired through Tailscale cannot reach this host any more.
        // Drop it, and remember it so the operator learns to pair it again.
        let now = now();
        let expiry = state.disk.inactive_expiry_secs;
        let stale = state.disk.devices.values().any(|r| !r.current(expiry))
            || state.disk.devices.values().any(|r| r.device.login != LOGIN)
            || state
                .disk
                .legacy_tailscale
                .iter()
                .any(|l| l.id.is_empty() || l.dropped_at.saturating_add(INACTIVE) <= now);
        if stale {
            state.update(|d| {
                let expiry = d.inactive_expiry_secs;
                d.devices.retain(|_, r| r.current(expiry));
                let dropped = d
                    .devices
                    .values()
                    .filter(|r| r.device.login != LOGIN)
                    .map(|r| LegacyPairing {
                        id: r.device.id.clone(),
                        label: r.device.label.clone(),
                        class: r.device.class,
                        dropped_at: now,
                    })
                    .collect::<Vec<_>>();
                d.devices.retain(|_, r| r.device.login == LOGIN);
                d.legacy_tailscale.extend(dropped);
                for entry in &mut d.legacy_tailscale {
                    if entry.id.is_empty() {
                        entry.id = random();
                    }
                }
                d.legacy_tailscale
                    .retain(|l| l.dropped_at.saturating_add(INACTIVE) > now);
            })?;
        }
        if state.disk.pauses.iter().any(|(id, _)| {
            state
                .disk
                .devices
                .get(id)
                .and_then(|row| row.device.worker.as_ref())
                .is_some_and(|grant| grant.may_launch)
        }) {
            state.update(|disk| {
                for id in disk.pauses.keys() {
                    if let Some(grant) = disk
                        .devices
                        .get_mut(id)
                        .and_then(|row| row.device.worker.as_mut())
                    {
                        grant.may_launch = false;
                    }
                }
            })?;
        }
        let checks = state.project_checks()?;
        if !checks.is_empty() {
            state.update(|disk| {
                for id in checks.keys() {
                    if let Some(grant) = disk
                        .devices
                        .get_mut(id)
                        .and_then(|row| row.device.worker.as_mut())
                    {
                        Self::limit_to_project_check(grant);
                    }
                }
            })?;
        }
        Ok(state)
    }

    /// Read-only inspection of current paired-device and incoming-link grants on disk
    /// without mutating registry files concurrently with the live web server.
    pub(crate) fn inspect(dir: &Path) -> io::Result<Self> {
        let mut disk: Disk = read_registry(&dir.join("remote.json"))?;
        disk.devices
            .retain(|_, r| r.device.class != DeviceClass::Host && r.device.worker.is_none());
        disk.pauses = read_registry(&dir.join(PAUSES))?;
        let workers: WorkerDisk = read_registry(&dir.join("incoming-worker-hosts.json"))?;
        disk.devices
            .extend(workers.devices.into_iter().filter(|(_, r)| {
                r.device.class == DeviceClass::Host
                    && r.device.worker.is_some()
                    && !r.device.terminal
            }));
        let expiry = disk.inactive_expiry_secs;
        disk.devices
            .retain(|_, r| r.current(expiry) && r.device.login == LOGIN);
        for id in disk.pauses.keys() {
            if let Some(grant) = disk
                .devices
                .get_mut(id)
                .and_then(|row| row.device.worker.as_mut())
            {
                grant.may_launch = false;
            }
        }
        let iroh = disk.iroh.then(|| WORKER_ANCHOR.to_owned());
        let mut state = Self {
            dir: dir.into(),
            disk,
            iroh,
            invites: HashMap::new(),
            window: None,
            pending: HashMap::new(),
            challenges: HashMap::new(),
            changed: watch::channel(0).0,
            pending_use: HashMap::new(),
            use_flush: None,
            persist_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        };
        let checks = state.project_checks()?;
        for id in checks.keys() {
            if let Some(grant) = state
                .disk
                .devices
                .get_mut(id)
                .and_then(|row| row.device.worker.as_mut())
            {
                Self::limit_to_project_check(grant);
            }
        }
        Ok(state)
    }
    /// Async lock that serializes disk-persisting `State` mutations so their
    /// `spawn_blocking` writes never race on disk while `State`'s mutex is unlocked.
    pub(crate) fn persist_lock(&self) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        std::sync::Arc::clone(&self.persist_lock)
    }
    /// Enable non-blocking `record_use` updates: `last_used` and `ClientIdentity`
    /// changes update in-memory state immediately and signal `flush` so a
    /// background blocking task persists them via [`Self::prepare_pending_use_flush`].
    pub(crate) fn enable_deferred_use_flush(&mut self, flush: tokio::sync::mpsc::Sender<()>) {
        self.use_flush = Some(flush);
    }
    /// Prepare a non-blocking flush of any deferred `last_used` / `ClientIdentity`
    /// updates so the `fsync` can run on a blocking thread without holding `State`.
    pub(crate) fn prepare_pending_use_flush(&self) -> io::Result<Option<StagedDiskWrite>> {
        if self.pending_use.is_empty() {
            return Ok(None);
        }
        self.prepare_update(|_| {}).map(Some)
    }
    /// Persist any deferred `last_used` / `ClientIdentity` updates to disk synchronously.
    #[cfg(test)]
    pub(crate) fn flush_pending_use(&mut self) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_pending_use_flush()? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
        }
        Ok(())
    }
    fn prepare_update(&self, change: impl FnOnce(&mut Disk)) -> io::Result<StagedDiskWrite> {
        let mut disk = self.disk.clone();
        let base_last_seen: HashMap<String, i64> = self
            .disk
            .devices
            .iter()
            .map(|(id, reg)| (id.clone(), reg.last_seen))
            .collect();
        let mut flushed_use = HashMap::with_capacity(self.pending_use.len());
        for (id, reported) in &self.pending_use {
            if let Some(reg) = disk.devices.get_mut(id) {
                let last_used = reg.last_used();
                reg.device.last_used = last_used;
                reg.device.client.refresh(reported.clone());
                flushed_use.insert(id.clone(), (last_used, reported.clone()));
            }
        }
        change(&mut disk);
        let (operators, workers) = disk.clone().split();
        let (old_operators, old_workers) = self.disk.clone().split();
        let mut files = Vec::new();
        let pauses_changed = disk.pauses != self.disk.pauses;
        // Record a new pause intent first. On restart, finish closing the grant
        // if the process stopped before that second write.
        let starting_pause = disk
            .pauses
            .keys()
            .any(|id| !self.disk.pauses.contains_key(id));
        if pauses_changed && starting_pause {
            files.push((PAUSES, serde_json::to_vec(&disk.pauses)?));
        }
        // Write the worker grants first, so a change that drops both groups
        // never leaves a worker grant behind the operator registry.
        if workers != old_workers && !(workers.devices.is_empty() && old_workers.devices.is_empty())
        {
            files.push(("incoming-worker-hosts.json", serde_json::to_vec(&workers)?));
        }
        if operators != old_operators {
            files.push(("remote.json", serde_json::to_vec(&operators)?));
        }
        if pauses_changed && !starting_pause {
            files.push((PAUSES, serde_json::to_vec(&disk.pauses)?));
        }
        Ok(StagedDiskWrite {
            plan: DiskWritePlan {
                dir: self.dir.clone(),
                files,
            },
            next_disk: disk,
            flushed_use,
            base_last_seen,
        })
    }
    pub(crate) fn commit_update(&mut self, mut staged: StagedDiskWrite) {
        // Preserve any concurrent `record_use` timestamps that actually
        // advanced after `prepare_update` while `State`'s mutex was released.
        for (id, next_reg) in &mut staged.next_disk.devices {
            if let Some(live_reg) = self.disk.devices.get(id)
                && staged
                    .base_last_seen
                    .get(id)
                    .is_some_and(|&base| live_reg.last_seen > base)
            {
                next_reg.last_seen = next_reg.last_seen.max(live_reg.last_seen);
            }
        }
        self.disk = staged.next_disk;
        self.pending_use.retain(|id, current| {
            let Some(reg) = self.disk.devices.get(id) else {
                return false;
            };
            !matches!(
                staged.flushed_use.get(id),
                Some((flushed_last_used, flushed_client))
                    if current == flushed_client && reg.last_seen <= *flushed_last_used
            )
        });
        if !self.pending_use.is_empty()
            && let Some(flush) = &self.use_flush
        {
            let _ = flush.try_send(());
        }
    }
    fn update(&mut self, change: impl FnOnce(&mut Disk)) -> io::Result<()> {
        let mut staged = self.prepare_update(change)?;
        staged.take_plan().write_to_disk()?;
        self.commit_update(staged);
        Ok(())
    }
    /// The host's own secret key, created on first use. It is the host's
    /// address for every device paired over iroh, so it is never replaced.
    pub fn iroh_key(&self) -> io::Result<[u8; 32]> {
        #[derive(Default, Serialize, Deserialize)]
        struct HostKey {
            key: Option<String>,
        }
        let saved: HostKey = read_registry(&self.dir.join("iroh-key.json"))?;
        if let Some(key) = saved.key {
            return B64
                .decode(key)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| io::Error::other("Stored host key is unreadable"));
        }
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("The host key needs OS randomness"))?;
        let key = HostKey {
            key: Some(B64.encode(bytes)),
        };
        write_registry(&self.dir, "iroh-key.json", &key)?;
        Ok(bytes)
    }
    /// Whether the saved configuration answers on the host key.
    pub fn iroh_enabled(&self) -> bool {
        self.disk.iroh
    }
    pub(crate) fn prepare_set_iroh(
        &self,
        origin: &Option<String>,
    ) -> io::Result<Option<StagedDiskWrite>> {
        let enabled = origin.is_some();
        if enabled != self.disk.iroh || (enabled && !self.disk.iroh_known) {
            self.prepare_update(|d| {
                d.iroh = enabled;
                d.iroh_known |= enabled;
            })
            .map(Some)
        } else {
            Ok(None)
        }
    }
    pub(crate) fn commit_set_iroh(&mut self, origin: Option<String>) {
        if origin != self.iroh {
            self.iroh = origin;
            if self.iroh.is_none() {
                // Nothing made for the key can be redeemed while it is off.
                self.invites.clear();
                self.pending.clear();
                self.challenges.clear();
                self.window = None;
            }
            self.signal();
        }
    }
    /// Record that the iroh listener started on `origin`, or that the user
    /// turned the host key off. The choice is saved; a listener that fails to
    /// start leaves it saved for the next start.
    #[cfg(test)]
    pub fn set_iroh(&mut self, origin: Option<String>) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_set_iroh(&origin)? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
        }
        self.commit_set_iroh(origin);
        Ok(())
    }
    /// The address invitations and windows are redeemed on.
    fn door(&self) -> io::Result<&String> {
        self.iroh
            .as_ref()
            .ok_or_else(|| io::Error::other("Turn on remote access first"))
    }
    pub(crate) fn signal(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1))
    }
    pub fn key_destinations_path(&self) -> std::path::PathBuf {
        self.dir.join("key-destinations.json")
    }
    pub fn mode_policy(
        &self,
        set: Option<ox_desk_core::host_policy::HostPolicy>,
    ) -> io::Result<ox_desk_core::host_policy::HostPolicy> {
        if let Some(policy) = set {
            policy.save(&self.dir)?;
            return Ok(policy);
        }
        ox_desk_core::host_policy::HostPolicy::read(&self.dir)
    }
    pub fn save_mode_policy(
        &self,
        policy: ox_desk_core::host_policy::HostPolicy,
        before: ox_desk_core::host_policy::HostPolicy,
    ) -> io::Result<ox_desk_core::host_policy::HostPolicy> {
        policy.save_if_current(&self.dir, before)?;
        Ok(policy)
    }
    /// The name clients show for this host: its profile name, or the
    /// machine's hostname. An iroh:// address carries no hostname.
    pub fn display_name(&self) -> String {
        self.host_profile(None)
            .ok()
            .map(|p| p.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(crate::paired_hosts::device_label)
    }
    pub fn host_profile(
        &self,
        edit: Option<crate::host_profile::Edit>,
    ) -> io::Result<crate::host_profile::HostProfile> {
        match edit {
            Some(edit) => edit.save(&self.dir),
            None => crate::host_profile::HostProfile::read(&self.dir),
        }
    }
    /// Read or change whether and where this host sends native push alerts.
    /// A change wakes the notification feed, which follows it without a
    /// restart.
    pub fn push_service(
        &self,
        edit: Option<crate::push_service::Edit>,
    ) -> io::Result<crate::push_service::PushService> {
        match edit {
            Some(edit) => {
                let saved = edit.save(&self.dir)?;
                self.changed.send_modify(|_| {});
                Ok(saved)
            }
            None => crate::push_service::PushService::read(&self.dir),
        }
    }
    pub fn confirm_terminal_start(&self) -> bool {
        self.disk.confirm_terminal_start
    }
    pub(crate) fn prepare_set_confirm_terminal_start(
        &self,
        enabled: bool,
    ) -> io::Result<Option<StagedDiskWrite>> {
        if self.disk.confirm_terminal_start == enabled {
            return Ok(None);
        }
        self.prepare_update(|d| d.confirm_terminal_start = enabled)
            .map(Some)
    }
    #[cfg(test)]
    pub fn set_confirm_terminal_start(&mut self, enabled: bool) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_set_confirm_terminal_start(enabled)? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
            self.signal();
        }
        Ok(())
    }
    pub fn inactive_expiry_days(&self) -> Option<u32> {
        self.disk
            .inactive_expiry_secs
            .map(|secs| (secs / (24 * 3600)).clamp(1, 3650) as u32)
    }
    pub(crate) fn prepare_set_inactive_expiry_days(
        &self,
        days: Option<u32>,
    ) -> io::Result<Option<StagedDiskWrite>> {
        let secs = match days {
            None => None,
            Some(d) if (1..=3650).contains(&d) => Some(i64::from(d) * 24 * 3600),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Pairing expiry must be between 1 and 3650 days, or never.",
                ));
            }
        };
        if self.disk.inactive_expiry_secs == secs {
            return Ok(None);
        }
        self.prepare_update(|d| {
            d.inactive_expiry_secs = secs;
            d.devices.retain(|_, r| r.current(secs));
        })
        .map(Some)
    }
    #[cfg(test)]
    pub fn set_inactive_expiry_days(&mut self, days: Option<u32>) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_set_inactive_expiry_days(days)? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
            self.signal();
        }
        Ok(())
    }
    pub fn reply(&self, pairing: Option<Pairing>) -> Reply {
        let expiry = self.disk.inactive_expiry_secs;
        let mut devices: Vec<_> = self
            .disk
            .devices
            .values()
            .filter(|r| r.current(expiry))
            .map(|r| {
                let mut device = Device {
                    last_used: r.last_used(),
                    ..r.device.clone()
                };
                if let Some(pending) = self.pending_use.get(&device.id) {
                    device.client.refresh(pending.clone());
                }
                device
            })
            .collect();
        sort_by_last_used(&mut devices);
        let (worker_hosts, devices) = devices
            .into_iter()
            .partition(|d| d.class == DeviceClass::Host);
        Reply {
            worker_links: None,
            worker_hosts,
            update: None,
            relay: None,
            host_service: None,
            profile: None,
            push_service: None,
            enabled: self.iroh.is_some(),
            port: 0,
            iroh: self.iroh.clone(),
            iroh_sockets: Vec::new(),
            iroh_relay: None,
            devices,
            pairing,
            window: self.window(),
            pending: self.pending(),
            legacy_tailscale: self.disk.legacy_tailscale.clone(),
            confirm_terminal_start: self.disk.confirm_terminal_start,
            pairing_expiry_days: self.inactive_expiry_days(),
        }
    }
    /// An invitation made by the operator on this host.
    pub fn invite(&mut self, grants: Grants) -> io::Result<Pairing> {
        self.create_invite(None, grants)
    }
    /// An invitation a paired operator device makes for another device. It
    /// can pass on terminal access only if it has it itself.
    pub fn device_invite(&mut self, id: &str, grants: Grants) -> io::Result<Pairing> {
        if !self.alive(id) || self.device_class(id) == Some(DeviceClass::Host) {
            return Err(io::Error::other("Device is no longer paired"));
        }
        if grants.terminal && !self.disk.devices[id].device.terminal {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "This device has no terminal access to pass on",
            ));
        }
        // Commands on this host are what terminal access gives a device, so
        // only a device that may run them itself can let another host do so.
        if grants.commands && !self.disk.devices[id].device.terminal {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Only a device with terminal access can invite a host to run commands",
            ));
        }
        self.create_invite(Some(id.to_owned()), grants)
    }
    /// A worker-only invitation a paired operator device asks for, so the
    /// host it runs on can link to this one.
    pub fn worker_invite(&mut self, id: &str) -> io::Result<Pairing> {
        if !self.alive(id) || self.device_class(id) == Some(DeviceClass::Host) {
            return Err(io::Error::other(
                "Pair an operator device to invite a worker host",
            ));
        }
        self.create_invite(
            Some(id.into()),
            Grants {
                worker: true,
                ..Grants::NONE
            },
        )
    }
    pub fn host_id(&self) -> io::Result<String> {
        let raw = fs::read_to_string(self.dir.join("host-id"))?;
        let id = raw.trim();
        if !crate::paired_hosts::valid_id(id) {
            return Err(io::Error::other("Invalid OX host identity"));
        }
        Ok(id.to_owned())
    }
    pub fn worker_directory(&self) -> PathBuf {
        self.dir.join("linked-work")
    }
    pub fn worker_links_path(&self) -> PathBuf {
        self.dir.join("worker-links.json")
    }
    pub fn memory_path(&self) -> PathBuf {
        ox_memory::store_path_for(&self.dir)
    }
    fn create_invite(&mut self, issuer: Option<String>, grants: Grants) -> io::Result<Pairing> {
        if !grants.valid() {
            return Err(io::Error::other(
                "An invitation grants device access, a host link (workers, commands or both) or both, and terminal access only with device access",
            ));
        }
        let origin = self.door()?.clone();
        let code = random();
        // Twelve independent base32 symbols (60 bits), with ambiguous letters omitted.
        const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
        let mut bytes = [0u8; 12];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("Pairing needs OS randomness"))?;
        let short: String = bytes
            .iter()
            .map(|b| char::from(ALPHABET[usize::from(b & 31)]))
            .collect();
        let expires_at = now() + PAIR_TTL;
        self.invites.retain(|_, v| v.expires > now());
        if self.invites.len() >= 16 {
            return Err(io::Error::other("Too many active pairing invitations"));
        }
        let render_qr = |url: &str| -> io::Result<String> {
            Ok(qrcode::QrCode::new(url)
                .map_err(io::Error::other)?
                .render::<qrcode::render::svg::Color>()
                .min_dimensions(240, 240)
                .build())
        };
        let url = format!("{origin}/#pair={code}");
        let qr_svg = render_qr(&url)?;
        let share_origin = crate::relay::status(self.dir()).share_origin(&origin);
        let share = if share_origin != origin {
            let url = format!("{share_origin}/#pair={code}");
            Some(crate::admin::PairingShare {
                qr_svg: render_qr(&url)?,
                url,
            })
        } else {
            None
        };
        self.invites.insert(
            digest(&code),
            Invite {
                grants,
                used: Grants::NONE,
                short_hash: digest(&short),
                issuer,
                expires: expires_at,
            },
        );
        Ok(Pairing {
            short_code: Some(format!("{}-{}-{}", &short[..4], &short[4..8], &short[8..])),
            url,
            qr_svg,
            share,
            expires_at,
            grants,
        })
    }
    /// What the invitation behind `code` grants, while it can be redeemed.
    pub fn invitation_grants(&self, code: &str) -> Option<Grants> {
        let short = (code.len() != 43)
            .then(|| crate::admin::manual_code(code).map(|c| digest(&c)))
            .flatten();
        let hash = digest(code);
        self.invites
            .iter()
            .find(|(h, invite)| {
                (**h == hash || short.as_ref() == Some(&invite.short_hash))
                    && invite.expires > now()
            })
            .map(|(_, invite)| invite.grants)
    }
    /// Redeem one role of an invitation. The role must be one the operator
    /// granted and not redeemed yet; the invitation goes away once every
    /// granted role is redeemed, or when it expires.
    pub fn pair<'a>(
        &mut self,
        code: &str,
        key: &str,
        signature: &str,
        label: &str,
        registration: impl Into<Enrollment<'a>>,
    ) -> Option<String> {
        let registration = registration.into();
        let role = registration.role();
        let Enrollment {
            class,
            source,
            client,
        } = registration;
        if code.len() > 43 || !valid_label(label) || source.is_some() != (role == Role::Worker) {
            return None;
        }
        let h = if code.len() == 43 {
            digest(code)
        } else {
            let normalized = crate::admin::manual_code(code)?;
            let short_hash = digest(&normalized);
            self.invites
                .iter()
                .find(|(_, invite)| invite.short_hash == short_hash)?
                .0
                .clone()
        };
        let invitation = self.invites.get(&h)?;
        if !invitation.grants.allows(role) || invitation.used.allows(role) {
            return None;
        }
        let (message, worker) = match source {
            Some(source) => (
                format!("{code}.host.{source}"),
                Some(self.worker_grant_for(source, invitation.grants)?),
            ),
            None => (code.to_owned(), None),
        };
        if invitation.expires <= now()
            || invitation
                .issuer
                .as_deref()
                .is_some_and(|id| !self.alive(id))
            || !verify(key, &message, signature)
        {
            return None;
        }
        // Terminal access comes from the invitation alone, and only a device
        // can hold it.
        let terminal = role == Role::Device && invitation.grants.terminal;
        let commands_only =
            worker.is_some() && !invitation.grants.worker && invitation.grants.commands;
        let (token, _) =
            self.register(key, label, class, terminal, (worker, commands_only), client)?;
        let invitation = self.invites.get_mut(&h)?;
        invitation.used = invitation.used.with(role);
        let granted = invitation.grants;
        let used = invitation.used;
        if (!granted.device || used.device) && (!granted.host_link() || used.host_link()) {
            self.invites.remove(&h);
        }
        Some(token)
    }
    /// A window opened by the operator for this host, not by the device that
    /// asks through it. Each request waits for the operator's decision.
    pub fn open_window(&mut self) -> io::Result<crate::admin::PairingWindow> {
        self.door()?;
        let window = Window {
            expires: now() + PAIR_TTL,
            paired: 0,
        };
        let info = window.info();
        self.window = Some(window);
        Ok(info)
    }
    pub fn close_window(&mut self) {
        self.window = None;
    }
    pub fn window(&self) -> Option<crate::admin::PairingWindow> {
        self.window
            .as_ref()
            .filter(|w| w.expires > now())
            .map(Window::info)
    }
    /// Ask to pair while a window is open. Nothing is granted yet: the
    /// operator on this host accepts or declines the request, so a process
    /// that can reach the loopback port cannot admit itself.
    pub fn request_window<'a>(
        &mut self,
        key: &str,
        label: &str,
        registration: impl Into<Enrollment<'a>>,
    ) -> Option<crate::admin::PendingPair> {
        let registration = registration.into();
        let role = registration.role();
        let Enrollment {
            class,
            source,
            client,
        } = registration;
        let window = self.window.as_ref().filter(|w| w.expires > now())?;
        // Abandoned requests must not keep the window full forever.
        self.pending.retain(|_, p| p.expires > now());
        if self.iroh.is_none()
            || window.paired + (self.pending.len() as u8) >= WINDOW_PAIRS
            || source.is_some() != (role == Role::Worker)
            || !valid_label(label)
        {
            return None;
        }
        if self.pending.len() >= PENDING_MAX {
            return None;
        }
        let id = random();
        let entry = Pending {
            client,
            key: key.to_owned(),
            label: label.trim().to_owned(),
            class,
            source: source.map(|s| s.to_ascii_lowercase()),
            expires: now() + PENDING_TTL,
            token: None,
            device: None,
        };
        let reply = entry.reply(&id);
        self.pending.insert(id, entry);
        Some(reply)
    }
    pub fn pending(&self) -> Vec<crate::admin::PendingPair> {
        let now = now();
        let mut rows: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.expires > now)
            .map(|(id, p)| p.reply(id))
            .collect();
        rows.sort_by(|a, b| a.expires_at.cmp(&b.expires_at).then(a.id.cmp(&b.id)));
        rows
    }
    /// The operator's decision. The device is only registered here.
    #[cfg(test)]
    pub fn approve_pending(&mut self, id: &str) -> Option<()> {
        self.approve_pending_with_terminal(id, false)
    }
    /// Approve a pending pairing request, optionally granting terminal access
    /// to an operator device. A host link approved here may launch workers
    /// but never holds terminal access or runs commands: the operator turns
    /// commands on for the link afterwards.
    pub fn approve_pending_with_terminal(&mut self, id: &str, terminal: bool) -> Option<()> {
        let entry = self.pending.get(id).filter(|p| p.expires > now())?;
        if entry.token.is_some() {
            return Some(());
        }
        let worker = match &entry.source {
            Some(source) => Some(self.worker_grant_for(
                source,
                Grants {
                    worker: true,
                    ..Grants::NONE
                },
            )?),
            None => None,
        };
        let (key, label, class) = (entry.key.clone(), entry.label.clone(), entry.class);
        let client = entry.client.clone();
        let grant_terminal = terminal && class != DeviceClass::Host;
        let (token, device) =
            self.register(&key, &label, class, grant_terminal, (worker, false), client)?;
        let entry = self.pending.get_mut(id)?;
        entry.token = Some(token);
        entry.device = Some(device);
        if let Some(window) = self.window.as_mut() {
            window.paired += 1;
            if window.paired >= WINDOW_PAIRS {
                self.window = None;
            }
        }
        Some(())
    }
    /// Withdraw a request. If the operator already accepted it, the device it
    /// registered is revoked too, so declining always means "no access".
    pub fn deny_pending(&mut self, id: &str) {
        if let Some(entry) = self.pending.remove(id)
            && let Some(device) = entry.device
        {
            let _ = self.revoke(&device);
        }
    }
    /// The asking device withdrew. Its own request id is the secret, so a
    /// client that stopped waiting can clean up after itself; an accepted
    /// request takes the device it registered with it.
    pub fn cancel_window(&mut self, id: &str) {
        let device = self
            .pending
            .get(id)
            .filter(|p| p.expires > now())
            .and_then(|p| p.device.clone());
        if let Some(device) = device {
            let _ = self.revoke(&device);
        }
        self.pending.remove(id);
    }
    /// The pair request's own view: pending, or the credential once accepted.
    pub fn poll_window(&mut self, id: &str) -> PollState {
        let now = now();
        if self.pending.get(id).is_none_or(|p| p.expires <= now) {
            self.pending.remove(id);
            return PollState::Unknown;
        }
        if let Some(p) = self.pending.get_mut(id)
            && let Some(token) = p.token.take()
        {
            self.pending.remove(id);
            return PollState::Approved(token);
        }
        PollState::Pending
    }
    /// The grant a host link starts with: the worker grants when `granted`
    /// includes workers, narrowed by what the receiver already allows this
    /// source host, and commands exactly when `granted` includes them.
    fn worker_grant_for(&self, source: &str, granted: Grants) -> Option<crate::admin::WorkerGrant> {
        if !crate::paired_hosts::valid_id(source)
            || self.host_id().ok()?.eq_ignore_ascii_case(source)
            || !granted.host_link()
        {
            return None;
        }
        let workers = granted.worker;
        let mut grant = crate::admin::WorkerGrant {
            source: source.to_ascii_lowercase(),
            may_launch: workers,
            may_sync_memory: workers,
            may_accept_moves: workers,
            // Routine definitions can contain private instructions and can
            // launch unattended turns, so the owner grants access separately.
            may_manage_routines: workers
                && self.disk.devices.values().any(|r| {
                    r.device
                        .worker
                        .as_ref()
                        .is_some_and(|prior| prior.source == source && prior.may_manage_routines)
                }),
            // Never carried over from an earlier link of the same source:
            // only this invitation, or the operator later, turns it on.
            may_run_commands: granted.commands,
            ceiling: ox_desk_core::modes::Level::Yolo,
        };
        // A replacement key keeps restrictions the receiver already set for
        // this source, even while the new key is still being persisted. A
        // link paired from a commands-only invitation holds no worker grant
        // to restrict with: its worker grants are off because they were never
        // given, whatever its command grant is now.
        for prior in self
            .disk
            .devices
            .values()
            .filter(|r| !r.commands_only)
            .filter_map(|r| r.device.worker.as_ref())
            .filter(|w| w.source == grant.source)
        {
            grant.may_launch &= prior.may_launch;
            grant.may_sync_memory &= prior.may_sync_memory;
            grant.may_accept_moves &= prior.may_accept_moves;
            grant.may_manage_routines &= prior.may_manage_routines;
            grant.ceiling = grant.ceiling.min(prior.ceiling);
        }
        if self
            .stored_project_checks()
            .ok()?
            .contains_key(&grant.source)
        {
            Self::limit_to_project_check(&mut grant);
        }
        Some(grant)
    }
    fn inherited_worker_pause(&self, source: &str) -> Option<PauseRecord> {
        let pauses: HashMap<String, PauseRecord> =
            read_registry(&self.dir.join(PAUSES)).unwrap_or_default();
        let restricted = self.disk.devices.iter().filter(|(_, row)| {
            !row.commands_only
                && row
                    .device
                    .worker
                    .as_ref()
                    .is_some_and(|grant| grant.source == source && !grant.may_launch)
        });
        let mut longest: Option<PauseRecord> = None;
        let mut may_resume = true;
        for (id, _) in restricted {
            if let Some(record) = pauses.get(id) {
                may_resume &= record.resume_launch;
                if longest.as_ref().is_none_or(|old| {
                    record.pause.until.unwrap_or(i64::MAX) > old.pause.until.unwrap_or(i64::MAX)
                }) {
                    longest = Some(record.clone());
                }
            } else {
                may_resume = false;
            }
        }
        longest.map(|mut pause| {
            pause.resume_launch = may_resume;
            pause
        })
    }

    fn register(
        &mut self,
        key: &str,
        label: &str,
        class: DeviceClass,
        terminal: bool,
        (worker, commands_only): (Option<crate::admin::WorkerGrant>, bool),
        client: ClientIdentity,
    ) -> Option<(String, String)> {
        // Returns the credential and the exact device it belongs to.
        let t = random();
        let id = random();
        let paired_at = now();
        let pause = worker
            .as_ref()
            .filter(|_| !commands_only)
            .and_then(|worker| self.inherited_worker_pause(&worker.source));
        let registered = Registered {
            last_seen: paired_at,
            terminal_generation: 0,
            device: Device {
                class,
                worker,
                terminal,
                id: id.clone(),
                login: LOGIN.into(),
                label: label.trim().into(),
                last_used: paired_at,
                paired_at: Some(paired_at),
                client,
                push_alerts: false,
            },
            token_hash: digest(&t),
            key: key.into(),
            push_preferences: Preferences::default(),
            approval_actions: false,
            endpoint: None,
            commands_only,
        };
        if self
            .disk
            .devices
            .values()
            .filter(|r| self.alive(&r.device.id))
            .count()
            >= 64
        {
            return None;
        }
        self.update(|d| {
            let expiry = d.inactive_expiry_secs;
            d.devices.retain(|_, r| r.current(expiry));
            d.devices.insert(id.clone(), registered);
            if let Some(pause) = pause {
                d.pauses.insert(id.clone(), pause);
            }
            // This device replaces one dropped Tailscale pairing of its kind.
            if let Some(i) = d.legacy_tailscale.iter().position(|l| l.class == class) {
                d.legacy_tailscale.remove(i);
            }
        })
        .ok()?;
        Some((t, id))
    }
    pub fn identity(&self, cookie: &str) -> Option<String> {
        if self.iroh.is_none() || cookie.len() != 43 {
            return None;
        }
        let hash = digest(cookie);
        let expiry = self.disk.inactive_expiry_secs;
        self.disk
            .devices
            .values()
            .find(|r| r.token_hash == hash && r.current(expiry))
            .map(|r| r.device.id.clone())
    }
    /// A current registration, while the host answers on its key.
    pub fn alive(&self, id: &str) -> bool {
        let expiry = self.disk.inactive_expiry_secs;
        self.iroh.is_some() && self.disk.devices.get(id).is_some_and(|r| r.current(expiry))
    }
    pub(crate) fn device_label(&self, id: &str) -> Option<String> {
        Some(self.disk.devices.get(id)?.device.label.clone())
    }
    pub fn device_class(&self, id: &str) -> Option<DeviceClass> {
        Some(self.disk.devices.get(id)?.device.class)
    }
    pub fn worker_grant(&self, id: &str) -> Option<&crate::admin::WorkerGrant> {
        if !self.alive(id) || self.device_class(id)? != DeviceClass::Host {
            return None;
        }
        self.disk.devices.get(id)?.device.worker.as_ref()
    }

    pub(crate) fn has_worker_grant_for_source(&self, source: &str) -> bool {
        self.disk
            .devices
            .keys()
            .any(|id| self.worker_grant(id).is_some_and(|g| g.source == source))
    }

    pub(crate) fn any_worker_grant_may_sync_memory(&self, source: &str) -> bool {
        self.disk.devices.keys().any(|id| {
            self.worker_grant(id)
                .is_some_and(|g| g.source == source && g.may_sync_memory)
        })
    }
    /// Read separately from the paired-device registry so an older running
    /// host can update its registry without discarding these settings.
    pub(crate) fn host_use(&self, source: &str) -> io::Result<crate::devices::HostUse> {
        Self::host_use_in(&self.host_use_entries()?, source)
    }

    pub(crate) fn host_uses(
        &self,
        devices: &[Device],
    ) -> io::Result<HashMap<String, crate::devices::HostUse>> {
        let entries = self.host_use_entries()?;
        devices
            .iter()
            .filter_map(|device| {
                let grant = device.worker.as_ref()?;
                Some(
                    Self::host_use_in(&entries, &grant.source)
                        .map(|setting| (device.id.clone(), setting)),
                )
            })
            .collect()
    }

    fn host_use_in(
        entries: &serde_json::Map<String, serde_json::Value>,
        source: &str,
    ) -> io::Result<crate::devices::HostUse> {
        entries
            .get(source)
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map(|setting| setting.unwrap_or_default())
            .map_err(io::Error::from)
    }

    fn host_use_entries(&self) -> io::Result<serde_json::Map<String, serde_json::Value>> {
        read_registry(&self.dir.join("host-use.json"))
    }

    pub(crate) fn cleanup_access(&self, source: &str) -> io::Result<bool> {
        Ok(self
            .host_use_entries()?
            .get(source)
            .and_then(|entry| entry["cleanup"].as_bool())
            .unwrap_or_default())
    }

    pub(crate) fn maintenance_state_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    pub(crate) fn edit_cleanup_access(
        &self,
        id: &str,
        before: bool,
        enabled: bool,
    ) -> io::Result<()> {
        let grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?;
        let mut entries = self.host_use_entries()?;
        let entry = entries
            .entry(grant.source.clone())
            .or_insert_with(|| serde_json::json!({}));
        let entry = entry
            .as_object_mut()
            .ok_or_else(|| io::Error::other("Stored host use record is unreadable"))?;
        if entry
            .get("cleanup")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_default()
            != before
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Disk cleanup access changed. Refresh before saving.",
            ));
        }
        entry.insert("cleanup".into(), enabled.into());
        Self::save_host_use_entries(&self.dir, &entries)
    }

    pub(crate) fn edit_host_use(
        &self,
        id: &str,
        before: &crate::devices::HostUse,
        mut after: crate::devices::HostUse,
    ) -> io::Result<crate::devices::HostUse> {
        let grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?;
        let mut entries = self.host_use_entries()?;
        let current = Self::host_use_in(&entries, &grant.source)?;
        if &current != before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Host use changed. Refresh this link before saving.",
            ));
        }
        after.note = after.note.trim().to_owned();
        if after.note.chars().count() > 512 || after.note.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter an agent note of up to 512 characters on one line.",
            ));
        }
        let entry = entries
            .entry(grant.source.clone())
            .or_insert_with(|| serde_json::json!({}));
        let entry = entry
            .as_object_mut()
            .ok_or_else(|| io::Error::other("Stored host use record is unreadable"))?;
        entry.insert("note".into(), after.note.clone().into());
        entry.insert("by_name".into(), after.by_name.into());
        Self::save_host_use_entries(&self.dir, &entries)?;
        Ok(after)
    }

    fn save_host_use_entries(
        dir: &Path,
        entries: &serde_json::Map<String, serde_json::Value>,
    ) -> io::Result<()> {
        let bytes = serde_json::to_vec(entries)?;
        if bytes.len() >= 1024 * 1024 {
            return Err(io::Error::other("Host use registry is full."));
        }
        write_registry_bytes(dir, "host-use.json", &bytes)
    }

    pub(crate) fn host_pause(&self, id: &str) -> Option<crate::devices::HostPause> {
        self.disk.pauses.get(id).map(|record| record.pause)
    }

    pub(crate) fn next_pause_expiry(
        &self,
    ) -> Option<(String, crate::devices::HostPause, std::time::Duration)> {
        let now = now();
        self.disk
            .pauses
            .iter()
            .filter(|(id, _)| self.worker_grant(id).is_some())
            .filter_map(|(id, record)| Some((record.pause.until?, id, record.pause)))
            .min_by_key(|(until, _, _)| *until)
            .map(|(until, id, pause)| {
                (
                    id.clone(),
                    pause,
                    std::time::Duration::from_secs(until.saturating_sub(now).max(0) as u64),
                )
            })
    }

    pub(crate) fn prepare_worker_pause(
        &self,
        id: &str,
        before: Option<crate::devices::HostPause>,
        length: Option<crate::devices::PauseLength>,
    ) -> io::Result<(StagedDiskWrite, Option<crate::devices::HostPause>)> {
        use crate::devices::{HostPause, PauseLength};
        let grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?;
        let previous = self.disk.pauses.get(id);
        if previous.map(|record| record.pause) != before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The pause changed. Refresh the link before saving.",
            ));
        }
        let protected = self.project_check(id)?.is_some();
        if protected && length.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "This link only allows the isolated project check.",
            ));
        }
        let resume_launch = !protected
            && match previous {
                None => grant.may_launch,
                Some(previous) => {
                    // An interrupted switch to an isolated check can have
                    // removed the durable pause before the in-memory commit.
                    let saved: HashMap<String, PauseRecord> =
                        read_registry(&self.dir.join(PAUSES))?;
                    saved.get(id) == Some(previous) && previous.resume_launch
                }
            };
        let changed = length.map(|length| HostPause {
            until: match length {
                PauseLength::Hour => Some(now().saturating_add(3600)),
                PauseLength::Day => Some(now().saturating_add(24 * 3600)),
                PauseLength::UntilResumed => None,
            },
        });
        let staged = self.prepare_update(|disk| {
            let grant = disk
                .devices
                .get_mut(id)
                .unwrap()
                .device
                .worker
                .as_mut()
                .unwrap();
            if let Some(pause) = changed {
                grant.may_launch = false;
                disk.pauses.insert(
                    id.to_owned(),
                    PauseRecord {
                        pause,
                        resume_launch,
                        extra: previous
                            .map(|record| record.extra.clone())
                            .unwrap_or_default(),
                    },
                );
            } else if previous.is_some() {
                grant.may_launch = resume_launch;
                disk.pauses.remove(id);
            }
        })?;
        Ok((staged, changed))
    }

    const PROJECT_CHECKS: &'static str = "linked-project-checks.json";

    fn stored_project_checks(&self) -> io::Result<HashMap<String, StoredProjectCheck>> {
        read_registry(&self.dir.join(Self::PROJECT_CHECKS))
    }

    pub(crate) fn project_checks(
        &self,
    ) -> io::Result<HashMap<String, crate::devices::ProjectCheck>> {
        let checks = self.stored_project_checks()?;
        Ok(self
            .disk
            .devices
            .iter()
            .filter_map(|(id, row)| {
                let source = &row.device.worker.as_ref()?.source;
                checks
                    .get(source)
                    .map(|stored| (id.clone(), stored.rule.clone()))
            })
            .collect())
    }

    pub(crate) fn project_check(
        &self,
        id: &str,
    ) -> io::Result<Option<crate::devices::ProjectCheck>> {
        let Some(grant) = self
            .disk
            .devices
            .get(id)
            .and_then(|row| row.device.worker.as_ref())
        else {
            return Ok(None);
        };
        Ok(self
            .stored_project_checks()?
            .remove(&grant.source)
            .map(|stored| stored.rule))
    }

    pub(crate) fn prepare_project_check(
        &self,
        id: &str,
        before: Option<crate::devices::ProjectCheck>,
        after: Option<crate::devices::ProjectCheck>,
    ) -> io::Result<StagedDiskWrite> {
        let source = &self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?
            .source;
        let mut checks = self.stored_project_checks()?;
        if checks.get(source).map(|entry| &entry.rule) != before.as_ref() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The allowed project changed. Refresh before saving.",
            ));
        }
        let enabling = after.is_some();
        if let Some(after) = after {
            let extra = checks
                .remove(source)
                .map(|stored| stored.extra)
                .unwrap_or_default();
            checks.insert(source.clone(), StoredProjectCheck { rule: after, extra });
        } else {
            checks.remove(source);
        }
        let mut staged = self.prepare_update(|disk| {
            if enabling {
                for (id, row) in &mut disk.devices {
                    if let Some(grant) = row
                        .device
                        .worker
                        .as_mut()
                        .filter(|grant| grant.source == *source)
                    {
                        Self::limit_to_project_check(grant);
                        // An older scheduled resume must not reopen access.
                        disk.pauses.remove(id);
                    }
                }
            }
        })?;
        // Cancel automatic resumes before closing the legacy grants. A pause
        // already has launches closed, so even a rollback between these writes
        // cannot use its timer to reopen them. Publish the check after all
        // legacy grants are closed.
        if let Some(index) = staged
            .plan
            .files
            .iter()
            .position(|(name, _)| *name == PAUSES)
        {
            staged.plan.files[..=index].rotate_right(1);
        }
        staged
            .plan
            .files
            .push((Self::PROJECT_CHECKS, serde_json::to_vec(&checks)?));
        Ok(staged)
    }

    fn limit_to_project_check(grant: &mut crate::admin::WorkerGrant) {
        grant.may_launch = false;
        grant.may_run_commands = false;
        grant.may_accept_moves = false;
        grant.may_manage_routines = false;
        grant.may_sync_memory = false;
    }

    fn require_ordinary_access(&self, id: &str, enabled: bool) -> io::Result<()> {
        if enabled && self.project_check(id)?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Clear the isolated project check before allowing broader access.",
            ));
        }
        Ok(())
    }

    pub(crate) fn prepare_edit_worker(
        &self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        may_launch: bool,
        ceiling: ox_desk_core::modes::Level,
        may_sync_memory: Option<bool>,
        may_accept_moves: Option<bool>,
    ) -> io::Result<StagedDiskWrite> {
        let mut grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?
            .clone();
        if &grant != before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Worker access changed. Refresh this link before saving.",
            ));
        }
        if self.host_pause(id).is_some() && may_launch != grant.may_launch {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Resume this link before changing worker launches.",
            ));
        }
        self.require_ordinary_access(
            id,
            may_launch || may_sync_memory == Some(true) || may_accept_moves == Some(true),
        )?;
        grant.may_launch = may_launch;
        grant.ceiling = ceiling;
        if let Some(allowed) = may_sync_memory {
            grant.may_sync_memory = allowed;
        }
        if let Some(allowed) = may_accept_moves {
            grant.may_accept_moves = allowed;
        }
        self.prepare_update(|disk| configure_workers(disk.devices.get_mut(id).unwrap(), grant))
    }
    #[cfg(test)]
    pub fn edit_worker(
        &mut self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        may_launch: bool,
        ceiling: ox_desk_core::modes::Level,
        may_sync_memory: Option<bool>,
        may_accept_moves: Option<bool>,
    ) -> io::Result<()> {
        let mut staged = self.prepare_edit_worker(
            id,
            before,
            may_launch,
            ceiling,
            may_sync_memory,
            may_accept_moves,
        )?;
        staged.take_plan().write_to_disk()?;
        self.commit_update(staged);
        self.signal();
        Ok(())
    }
    pub(crate) fn prepare_routine_access(
        &self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        enabled: bool,
    ) -> io::Result<StagedDiskWrite> {
        let mut grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?
            .clone();
        if &grant != before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Worker access changed. Refresh this link before saving.",
            ));
        }
        self.require_ordinary_access(id, enabled)?;
        grant.may_manage_routines = enabled;
        self.prepare_update(|disk| configure_workers(disk.devices.get_mut(id).unwrap(), grant))
    }
    #[cfg(test)]
    pub(crate) fn routine_access(
        &mut self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        enabled: bool,
    ) -> io::Result<()> {
        let mut staged = self.prepare_routine_access(id, before, enabled)?;
        staged.take_plan().write_to_disk()?;
        self.commit_update(staged);
        self.signal();
        Ok(())
    }
    pub(crate) fn prepare_command_access(
        &self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        enabled: bool,
    ) -> io::Result<StagedDiskWrite> {
        let mut grant = self
            .worker_grant(id)
            .ok_or_else(|| io::Error::other("Unknown worker link"))?
            .clone();
        if &grant != before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Host link access changed. Refresh this link before saving.",
            ));
        }
        self.require_ordinary_access(id, enabled)?;
        grant.may_run_commands = enabled;
        self.prepare_update(|disk| disk.devices.get_mut(id).unwrap().device.worker = Some(grant))
    }
    /// Turn the link's command grant on or off. Turning it off, like
    /// revoking the link, ends the shells it has open (see `host_shell`).
    #[cfg(test)]
    pub(crate) fn command_access(
        &mut self,
        id: &str,
        before: &crate::admin::WorkerGrant,
        enabled: bool,
    ) -> io::Result<()> {
        let mut staged = self.prepare_command_access(id, before, enabled)?;
        staged.take_plan().write_to_disk()?;
        self.commit_update(staged);
        self.signal();
        Ok(())
    }
    /// Whether the link `id` may run commands here now, for `source`.
    pub(crate) fn may_run_commands(&self, id: &str, source: Option<&str>) -> bool {
        self.worker_grant(id)
            .is_some_and(|g| g.may_run_commands && source.is_none_or(|s| g.source == s))
    }
    /// Whether recording `endpoint` for `id` requires a registry write.
    pub fn needs_endpoint(&self, id: &str, endpoint: &str) -> bool {
        self.alive(id)
            && self
                .disk
                .devices
                .get(id)
                .and_then(|r| r.endpoint.as_deref())
                != Some(endpoint)
    }
    pub(crate) fn prepare_note_endpoint(
        &self,
        id: &str,
        endpoint: &str,
    ) -> io::Result<Option<StagedDiskWrite>> {
        if !self.needs_endpoint(id, endpoint) {
            return Ok(None);
        }
        self.prepare_update(|d| d.devices.get_mut(id).unwrap().endpoint = Some(endpoint.to_owned()))
            .map(Some)
    }
    /// Record the endpoint key a current device connected with. A new or
    /// changed key wakes the relay vouching.
    pub fn note_endpoint(&mut self, id: &str, endpoint: &str) {
        if let Ok(Some(mut staged)) = self.prepare_note_endpoint(id, endpoint)
            && staged.take_plan().write_to_disk().is_ok()
        {
            self.commit_update(staged);
            self.signal();
        }
    }
    /// The endpoint keys of the current paired devices and worker links.
    pub fn relay_endpoint_ids(&self) -> Vec<String> {
        let expiry = self.disk.inactive_expiry_secs;
        self.disk
            .devices
            .values()
            .filter(|r| r.current(expiry))
            .filter_map(|r| r.endpoint.clone())
            .collect()
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn active_device(&mut self, id: &str) -> bool {
        if !self.alive(id) {
            return false;
        }
        self.record_use(id, ClientIdentity::default());
        true
    }
    fn record_use(&mut self, id: &str, reported: ClientIdentity) {
        let registration = self.disk.devices.get_mut(id).unwrap();
        registration.last_seen = now().max(registration.last_seen);
        let last_used = registration.last_used();
        let mut effective_client = registration.device.client.clone();
        if let Some(pending) = self.pending_use.get(id) {
            effective_client.refresh(pending.clone());
        }
        let client_changed = effective_client.differs_from(&reported);
        let time_due = last_used.saturating_sub(registration.device.last_used) >= 60;
        if time_due || client_changed {
            if let Some(flush) = &self.use_flush {
                self.pending_use
                    .entry(id.to_owned())
                    .or_default()
                    .refresh(reported);
                let _ = flush.try_send(());
            } else {
                let _ = self.update(|d| {
                    let device = &mut d.devices.get_mut(id).unwrap().device;
                    device.last_used = last_used;
                    device.client.refresh(reported);
                });
            }
        }
    }
    pub fn terminal_generation(&self, id: &str) -> Option<u64> {
        let r = self.disk.devices.get(id)?;
        (self.alive(id) && r.device.terminal).then_some(r.terminal_generation)
    }
    pub(crate) fn prepare_terminal_grant(
        &self,
        id: &str,
        enabled: bool,
    ) -> io::Result<Option<StagedDiskWrite>> {
        let r = self
            .disk
            .devices
            .get(id)
            .ok_or_else(|| io::Error::other("Unknown paired device"))?;
        if r.device.class == DeviceClass::Host {
            return Err(io::Error::other(
                "Pair an operator device for terminal access",
            ));
        }
        if r.device.terminal == enabled {
            return Ok(None);
        }
        let generation = r
            .terminal_generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Device generation exhausted"))?;
        self.prepare_update(|disk| {
            let r = disk.devices.get_mut(id).expect("registered device");
            r.device.terminal = enabled;
            r.terminal_generation = generation;
        })
        .map(Some)
    }
    pub(crate) fn commit_terminal_grant(&mut self, id: &str) {
        self.challenges
            .retain(|_, c| c.id != id || c.purpose != Purpose::Terminal);
        self.signal();
    }
    #[cfg(test)]
    pub fn terminal_grant(&mut self, id: &str, enabled: bool) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_terminal_grant(id, enabled)? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
            self.commit_terminal_grant(id);
        }
        Ok(())
    }
    pub(crate) fn prepare_rename_device(
        &self,
        id: &str,
        label: &str,
    ) -> io::Result<Option<StagedDiskWrite>> {
        if !valid_label(label) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter a device name of 1 to 64 characters without control characters.",
            ));
        }
        let expiry = self.disk.inactive_expiry_secs;
        let device = &self
            .disk
            .devices
            .get(id)
            .filter(|r| r.current(expiry))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Unknown paired device"))?
            .device;
        let label = label.trim();
        if device.label == label {
            return Ok(None);
        }
        self.prepare_update(|d| d.devices.get_mut(id).unwrap().device.label = label.to_owned())
            .map(Some)
    }
    #[cfg(test)]
    pub fn rename_device(&mut self, id: &str, label: &str) -> io::Result<()> {
        if let Some(mut staged) = self.prepare_rename_device(id, label)? {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
        }
        Ok(())
    }
    pub(crate) fn prepare_dismiss_legacy_pairing(
        &self,
        id: &str,
    ) -> io::Result<Option<StagedDiskWrite>> {
        if self
            .disk
            .legacy_tailscale
            .iter()
            .any(|entry| entry.id == id)
        {
            self.prepare_update(|d| d.legacy_tailscale.retain(|entry| entry.id != id))
                .map(Some)
        } else {
            Ok(None)
        }
    }
    pub fn push_alerts_enabled(&self, id: &str) -> bool {
        let expiry = self.disk.inactive_expiry_secs;
        self.disk.devices.get(id).is_some_and(|r| {
            r.device.class == DeviceClass::Phone
                && r.current(expiry)
                && r.push_preferences.alerts_enabled()
        })
    }
    pub(crate) fn prepare_revoke(&self, id: &str) -> io::Result<StagedDiskWrite> {
        self.prepare_update(|d| {
            d.devices.remove(id);
            d.pauses.remove(id);
        })
    }
    pub(crate) fn commit_revoke(&mut self, id: &str) {
        self.challenges.retain(|_, c| c.id != id);
        self.invites
            .retain(|_, invite| invite.issuer.as_deref() != Some(id));
        self.signal();
    }
    pub fn revoke(&mut self, id: &str) -> io::Result<()> {
        let mut staged = self.prepare_revoke(id)?;
        staged.take_plan().write_to_disk()?;
        self.commit_update(staged);
        self.commit_revoke(id);
        Ok(())
    }
    /// Tests: the host forgets every challenge it issued, as it does after a minute.
    #[cfg(test)]
    pub(crate) fn forget_challenges(&mut self) {
        self.challenges.clear();
    }
    pub fn challenge(
        &mut self,
        id: &str,
        purpose: Purpose,
        client: Option<ClientIdentity>,
    ) -> Option<String> {
        self.challenges.retain(|_, c| c.expires > now());
        if !self.alive(id)
            || (self.device_class(id)? == DeviceClass::Host) != (purpose == Purpose::Worker)
            || self.challenges.len() >= 256
            || self.challenges.values().filter(|c| c.id == id).count() >= 8
        {
            return None;
        }
        let nonce = random();
        self.challenges.insert(
            nonce.clone(),
            Challenge {
                client: client.unwrap_or_default(),
                id: id.into(),
                purpose,
                expires: now() + 60,
            },
        );
        Some(nonce)
    }
    /// Whether `nonce` is a challenge this host still holds, unexpired. A
    /// proof with a nonce that is not held is refused before anything runs.
    pub fn holds_challenge(&self, nonce: &str) -> bool {
        self.challenges
            .get(nonce)
            .is_some_and(|challenge| challenge.expires > now())
    }
    pub fn prove(&mut self, id: &str, purpose: Purpose, nonce: &str, sig: &str) -> bool {
        self.prove_message(id, purpose, nonce, sig, nonce)
    }
    pub fn prove_worker(&mut self, id: &str, nonce: &str, sig: &str, request: &str) -> bool {
        self.worker_grant(id).is_some()
            && self.prove_message(
                id,
                Purpose::Worker,
                nonce,
                sig,
                &format!("{nonce}.{}", digest(request)),
            )
    }
    pub fn prove_settings(&mut self, id: &str, nonce: &str, sig: &str, request: &str) -> bool {
        let message = format!("{nonce}.{}", digest(request));
        self.prove_message(id, Purpose::Settings, nonce, sig, &message)
    }
    pub fn prove_terminal(
        &mut self,
        id: &str,
        nonce: &str,
        sig: &str,
        request: &str,
    ) -> Option<u64> {
        let grant = self.terminal_generation(id)?;
        self.prove_message(
            id,
            Purpose::Terminal,
            nonce,
            sig,
            &format!("{nonce}.{}", digest(request)),
        )
        .then_some(grant)
    }
    fn prove_message(
        &mut self,
        id: &str,
        purpose: Purpose,
        nonce: &str,
        sig: &str,
        message: &str,
    ) -> bool {
        let Some(c) = self.challenges.remove(nonce) else {
            return false;
        };
        let Some(r) = self.disk.devices.get(id) else {
            return false;
        };
        if c.id != id
            || c.purpose != purpose
            || c.expires <= now()
            || !self.alive(id)
            || !verify(&r.key, message, sig)
        {
            return false;
        }
        self.record_use(id, c.client);
        true
    }
    pub(crate) fn prepare_push_preferences(
        &self,
        id: &str,
        change: Option<PreferenceEdit>,
    ) -> io::Result<(Option<StagedDiskWrite>, PreferenceState)> {
        if !self.alive(id) {
            return Err(io::Error::other("Device expired"));
        }
        if change.is_some_and(|change| change.event == Preference::FcmSessionAlerts)
            && self.device_class(id) != Some(DeviceClass::Phone)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The session alert opt-in is for a paired phone",
            ));
        }
        let registration = &self.disk.devices[id];
        let mut preferences = registration.push_preferences;
        let staged = if let Some(change) = change {
            preferences.set(change);
            if preferences != registration.push_preferences {
                Some(self.prepare_update(|disk| {
                    disk.devices.get_mut(id).unwrap().push_preferences = preferences;
                })?)
            } else {
                None
            }
        } else {
            None
        };
        Ok((
            staged,
            PreferenceState {
                preferences,
                subscribed: false,
            },
        ))
    }

    #[cfg(test)]
    pub(crate) fn push_preferences(
        &mut self,
        id: &str,
        change: Option<PreferenceEdit>,
    ) -> io::Result<PreferenceState> {
        let (staged, state) = self.prepare_push_preferences(id, change)?;
        if let Some(mut staged) = staged {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
            self.signal();
        }
        Ok(state)
    }

    pub(crate) fn prepare_approval_actions(
        &self,
        id: &str,
        enabled: Option<bool>,
    ) -> io::Result<(Option<StagedDiskWrite>, Option<bool>)> {
        if !self.alive(id) || self.device_class(id) != Some(DeviceClass::Phone) {
            return Ok((None, None));
        }
        let current = self.disk.devices[id].approval_actions;
        let staged = if let Some(enabled) = enabled.filter(|enabled| *enabled != current) {
            Some(self.prepare_update(|disk| {
                disk.devices.get_mut(id).unwrap().approval_actions = enabled;
            })?)
        } else {
            None
        };
        Ok((staged, Some(enabled.unwrap_or(current))))
    }

    /// Read or change a phone's explicit opt-in for notification decisions.
    /// Enrollment and ordinary alert preferences are independent settings.
    pub(crate) fn approval_actions(
        &mut self,
        id: &str,
        enabled: Option<bool>,
    ) -> io::Result<Option<bool>> {
        let (staged, result) = self.prepare_approval_actions(id, enabled)?;
        if let Some(mut staged) = staged {
            staged.take_plan().write_to_disk()?;
            self.commit_update(staged);
        }
        Ok(result)
    }

    pub(crate) fn allows_push(&self, id: &str, event: Event) -> bool {
        self.disk
            .devices
            .get(id)
            .is_some_and(|registration| registration.push_preferences.allows(event))
    }
    /// Whether a phone explicitly opted in to typed session alerts on a
    /// durable FCM relay. The per-event switch is checked separately.
    pub(crate) fn allows_fcm_session_alerts(&self, id: &str) -> bool {
        self.disk
            .devices
            .get(id)
            .is_some_and(|registration| registration.push_preferences.fcm_session_alerts())
    }
}
fn verify(key: &str, challenge: &str, sig: &str) -> bool {
    let (Ok(k), Ok(s)) = (B64.decode(key), B64.decode(sig)) else {
        return false;
    };
    if k.len() != 65 || s.len() != 64 || PublicKey::from_sec1_bytes(&k).is_err() {
        return false;
    }
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, k)
        .verify(challenge.as_bytes(), &s)
        .is_ok()
}
/// Save worker access the operator set on a link. A link that began as
/// commands only has worker access of its own from here on, so what the
/// operator chose restricts later links of the same host like any other.
fn configure_workers(record: &mut Registered, grant: crate::admin::WorkerGrant) {
    record.device.worker = Some(grant);
    record.commands_only = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::{
        ecdsa::{Signature, SigningKey, signature::Signer},
        elliptic_curve::rand_core::OsRng,
    };
    const HOST_ID: &str = "b302b350-a07d-435d-bb7b-b675156681db";
    const SOURCE: &str = "74b2c731-b9f0-4b05-8672-3c42062b190a";
    fn sign(k: &SigningKey, nonce: &str) -> String {
        let sig: Signature = k.sign(nonce.as_bytes());
        B64.encode(sig.to_bytes())
    }
    /// The address a host answering on its key reports.
    fn address() -> String {
        format!("iroh://{}", "a".repeat(64))
    }
    fn private() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        fs::write(dir.path().join("host-id"), HOST_ID).unwrap();
        dir
    }
    /// Load the state and start answering on the key, as the server does.
    fn open(dir: &Path) -> State {
        let mut state = State::load(dir).unwrap();
        state.set_iroh(Some(address())).unwrap();
        state
    }
    fn device_key() -> (SigningKey, String) {
        let key = SigningKey::random(&mut OsRng);
        let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        (key, public)
    }
    fn long_code(pairing: &Pairing) -> String {
        pairing.url.split_once("#pair=").unwrap().1.to_owned()
    }
    fn worker() -> Enrollment<'static> {
        Enrollment {
            class: DeviceClass::Host,
            client: Default::default(),
            source: Some(SOURCE),
        }
    }
    struct Unpin;
    impl Drop for Unpin {
        fn drop(&mut self) {
            CLOCK.with(|c| c.set(None));
        }
    }
    fn at(t: i64) {
        CLOCK.with(|c| c.set(Some(t)))
    }

    /// Regression: a `ox host pair --worker-host` invitation pasted in
    /// Desktop's Add host became a plain desktop device. `/api/pair` refused
    /// a desktop on a worker invitation, but the pairing window accepted any
    /// class and its approval registered a desktop, with no worker link. An
    /// invitation now carries grants: one granting device and worker access
    /// redeems once as each role, and the two registrations keep their roles.
    #[test]
    fn a_worker_host_invitation_redeemed_in_add_host_pairs_the_desktop_and_then_its_worker_link() {
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        let grants = Grants {
            device: true,
            terminal: false,
            worker: true,
            commands: false,
        };
        let pairing = s.invite(grants).unwrap();
        assert_eq!(pairing.grants, grants);
        let short = pairing.short_code.clone().unwrap();
        let long = long_code(&pairing);
        assert_eq!(s.invitation_grants(&long), Some(grants));
        assert_eq!(s.invitation_grants(&short), Some(grants));

        // Add host redeems the device role with the typed code.
        let desktop = s
            .pair(
                &short,
                &public,
                &sign(&key, &short),
                "Laptop",
                DeviceClass::Desktop,
            )
            .unwrap();
        let desktop = s.identity(&desktop).unwrap();
        assert_eq!(s.device_class(&desktop), Some(DeviceClass::Desktop));
        assert!(s.worker_grant(&desktop).is_none());
        assert!(s.terminal_generation(&desktop).is_none());
        assert_eq!(s.invitation_grants(&long), Some(grants), "worker role left");

        // A second device redemption is refused: each role is redeemed once.
        assert!(
            s.pair(
                &long,
                &public,
                &sign(&key, &long),
                "Again",
                DeviceClass::Phone
            )
            .is_none()
        );
        // The worker link redeems the worker role of the same invitation.
        let message = format!("{long}.host.{SOURCE}");
        let host = s
            .pair(
                &long,
                &public,
                &sign(&key, &message),
                "Laptop host",
                worker(),
            )
            .unwrap();
        let host = s.identity(&host).unwrap();
        assert_ne!(host, desktop);
        assert_eq!(s.device_class(&host), Some(DeviceClass::Host));
        assert_eq!(s.worker_grant(&host).unwrap().source, SOURCE);
        assert!(s.terminal_generation(&host).is_none());

        // Every granted role is used: the invitation is gone.
        assert_eq!(s.invitation_grants(&long), None);
        assert_eq!(s.invitation_grants(&short), None);
        assert!(
            s.pair(&long, &public, &sign(&key, &message), "Third", worker())
                .is_none()
        );
        assert!(
            s.pair(
                &short,
                &public,
                &sign(&key, &short),
                "Third",
                DeviceClass::Desktop
            )
            .is_none()
        );
        let reply = s.reply(None);
        assert_eq!(reply.devices.len(), 1);
        assert_eq!(reply.worker_hosts.len(), 1);
    }

    #[test]
    fn an_invitation_refuses_every_role_it_does_not_grant() {
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        // A device-only invitation refuses a worker link.
        let device = long_code(&s.invite(Grants::DEVICE).unwrap());
        let message = format!("{device}.host.{SOURCE}");
        assert!(
            s.pair(&device, &public, &sign(&key, &message), "Host", worker())
                .is_none()
        );
        let operator = s
            .pair(
                &device,
                &public,
                &sign(&key, &device),
                "Phone",
                DeviceClass::Phone,
            )
            .unwrap();
        let operator = s.identity(&operator).unwrap();
        assert!(s.terminal_generation(&operator).is_none());

        // A worker-only invitation from a paired device refuses a device.
        let pairing = s.worker_invite(&operator).unwrap();
        assert_eq!(
            pairing.grants,
            Grants {
                worker: true,
                ..Grants::NONE
            }
        );
        let code = long_code(&pairing);
        assert!(
            s.pair(
                &code,
                &public,
                &sign(&key, &code),
                "Laptop",
                DeviceClass::Desktop
            )
            .is_none()
        );
        let message = format!("{code}.host.{SOURCE}");
        assert!(
            s.pair(&code, &public, &sign(&key, &message), "Host", worker())
                .is_some()
        );

        // Terminal access goes to the device, never to the host link, even
        // when the link may run commands: that is its own grant, served by
        // the host shell service, never a device terminal.
        let all = Grants {
            device: true,
            terminal: true,
            worker: true,
            commands: true,
        };
        let code = long_code(&s.invite(all).unwrap());
        let phone = s
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Phone",
                DeviceClass::Phone,
            )
            .unwrap();
        let phone = s.identity(&phone).unwrap();
        assert!(s.terminal_generation(&phone).is_some());
        let message = format!("{code}.host.{SOURCE}");
        let host = s
            .pair(&code, &public, &sign(&key, &message), "Host", worker())
            .unwrap();
        let host = s.identity(&host).unwrap();
        assert!(s.terminal_generation(&host).is_none());
        assert!(s.challenge(&host, Purpose::Terminal, None).is_none());
        assert!(s.may_run_commands(&host, Some(SOURCE)));
        assert!(!s.may_run_commands(&phone, None));
        // The terminal grant of a device cannot be given to a host link.
        assert!(s.terminal_grant(&host, true).is_err());

        // Nothing, or terminal access without a device, is not an invitation.
        assert!(s.invite(Grants::NONE).is_err());
        assert!(
            s.invite(Grants {
                terminal: true,
                ..Grants::NONE
            })
            .is_err()
        );
        assert!(
            s.invite(Grants {
                terminal: true,
                worker: true,
                device: false,
                commands: false,
            })
            .is_err()
        );
    }

    #[test]
    fn terminal_access_comes_only_from_the_invitation_or_a_device_that_has_it() {
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        let redeem = |s: &mut State, pairing: &Pairing| {
            let code = long_code(pairing);
            let cookie = s
                .pair(
                    &code,
                    &public,
                    &sign(&key, &code),
                    "Phone",
                    DeviceClass::Phone,
                )
                .unwrap();
            s.identity(&cookie).unwrap()
        };
        let plain = s.invite(Grants::DEVICE).unwrap();
        let plain = redeem(&mut s, &plain);
        assert!(s.terminal_generation(&plain).is_none());
        // A window approval grants no terminal access either.
        s.open_window().unwrap();
        let asked = s
            .request_window(&public, "Laptop", DeviceClass::Desktop)
            .unwrap();
        s.approve_pending(&asked.id).unwrap();
        let PollState::Approved(cookie) = s.poll_window(&asked.id) else {
            panic!("accepted request");
        };
        let windowed = s.identity(&cookie).unwrap();
        assert!(s.terminal_generation(&windowed).is_none());

        // A device without terminal access cannot invite one with it.
        let terminal = Grants {
            terminal: true,
            ..Grants::DEVICE
        };
        let refused = s.device_invite(&plain, terminal).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        // A device that has it can pass it on.
        s.terminal_grant(&plain, true).unwrap();
        let passed = s.device_invite(&plain, terminal).unwrap();
        assert_eq!(passed.grants, terminal);
        let trusted = redeem(&mut s, &passed);
        assert!(s.terminal_generation(&trusted).is_some());
        // A worker host link cannot invite a device at all.
        let message_code = long_code(
            &s.invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap(),
        );
        let message = format!("{message_code}.host.{SOURCE}");
        let host = s
            .pair(
                &message_code,
                &public,
                &sign(&key, &message),
                "Host",
                worker(),
            )
            .unwrap();
        let host = s.identity(&host).unwrap();
        assert!(s.device_invite(&host, Grants::DEVICE).is_err());
    }

    #[test]
    fn a_reply_keeps_the_fields_the_previous_desktop_requires() {
        let dir = private();
        let mut s = open(dir.path());
        let (_, public) = device_key();
        s.open_window().unwrap();
        s.request_window(&public, "Laptop", DeviceClass::Desktop)
            .unwrap();
        let reply = serde_json::to_value(s.reply(None)).unwrap();
        // The previous release's admin::Reply and PendingPair have no default
        // for these, so a reply without them fails to read there.
        assert_eq!(reply["port"], 0);
        assert_eq!(reply["pending"][0]["login"], crate::iroh_link::LOGIN);
    }

    #[test]
    fn a_pairing_window_records_the_role_asked_for_and_approval_keeps_it() {
        let dir = private();
        let mut s = open(dir.path());
        let (_, public) = device_key();
        s.open_window().unwrap();
        // A role and its source must agree.
        assert!(
            s.request_window(
                &public,
                "Host",
                Enrollment {
                    class: DeviceClass::Host,
                    client: Default::default(),
                    source: None
                }
            )
            .is_none()
        );
        assert!(
            s.request_window(
                &public,
                "Phone",
                Enrollment {
                    class: DeviceClass::Phone,
                    client: Default::default(),
                    source: Some(SOURCE)
                }
            )
            .is_none()
        );
        let desktop = s
            .request_window(&public, "Laptop", DeviceClass::Desktop)
            .unwrap();
        assert_eq!(desktop.role, Role::Device);
        assert_eq!(desktop.class, DeviceClass::Desktop);
        let link = s.request_window(&public, "Studio", worker()).unwrap();
        assert_eq!(link.role, Role::Worker);
        assert_eq!(link.class, DeviceClass::Host);
        let listed = s.pending();
        assert!(
            listed
                .iter()
                .any(|p| p.id == desktop.id && p.role == Role::Device)
        );
        assert!(
            listed
                .iter()
                .any(|p| p.id == link.id && p.role == Role::Worker)
        );

        for (request, class) in [(desktop, DeviceClass::Desktop), (link, DeviceClass::Host)] {
            s.approve_pending(&request.id).unwrap();
            let PollState::Approved(cookie) = s.poll_window(&request.id) else {
                panic!("accepted request");
            };
            let id = s.identity(&cookie).unwrap();
            assert_eq!(s.device_class(&id), Some(class));
            assert_eq!(
                s.worker_grant(&id).is_some(),
                class == DeviceClass::Host,
                "only the worker request becomes a worker link"
            );
            assert!(s.terminal_generation(&id).is_none());
        }
    }

    #[test]
    fn pairing_window_retains_the_reported_identity_and_rename_only_changes_the_label() {
        let _unpin = Unpin;
        let start = 1_960_000_000;
        at(start);
        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        state.open_window().unwrap();
        let identity = ClientIdentity::new(Some("Android"), Some("1.2.3"));
        let request = state
            .request_window(
                &public,
                "Pixel · Android",
                Enrollment {
                    class: DeviceClass::Phone,
                    source: None,
                    client: identity.clone(),
                },
            )
            .unwrap();
        at(start + 10);
        state.approve_pending(&request.id).unwrap();
        let PollState::Approved(cookie) = state.poll_window(&request.id) else {
            panic!("approved pairing");
        };
        let id = state.identity(&cookie).unwrap();
        assert_eq!(state.disk.devices[&id].device.paired_at, Some(start + 10));

        for invalid in ["   ", "multi\nline", &"a".repeat(65)] {
            assert_eq!(
                state.rename_device(&id, invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        state.rename_device(&id, "  Work phone  ").unwrap();
        let nonce = state
            .challenge(
                &id,
                Purpose::Connect,
                Some(ClientIdentity::new(None, Some("1.2.4"))),
            )
            .unwrap();
        assert!(!state.prove(&id, Purpose::Connect, &nonce, "invalid signature"));
        assert_eq!(state.disk.devices[&id].device.client, identity);
        at(start + 12);
        state
            .register(
                &public,
                "Second phone",
                DeviceClass::Phone,
                false,
                (None, false),
                Default::default(),
            )
            .unwrap();
        at(start + 15);
        assert!(state.active_device(&id));
        assert_eq!(state.disk.devices[&id].device.last_used, start + 10);
        let devices = state.reply(None).devices;
        assert_eq!(devices[0].id, id);
        assert_eq!(devices[0].last_used, start + 15);
        at(start + 310);
        let nonce = state.challenge(&id, Purpose::Connect, None).unwrap();
        assert!(state.prove(&id, Purpose::Connect, &nonce, &sign(&key, &nonce)));

        let reopened = open(dir.path());
        assert_eq!(reopened.identity(&cookie).as_deref(), Some(id.as_str()));
        let device = &reopened.reply(None).devices[0];
        assert_eq!(device.label, "Work phone");
        assert_eq!(device.client, identity);
        assert_eq!(device.paired_at, Some(start + 10));
        assert_eq!(device.last_used, start + 310);
    }

    #[test]
    fn the_registry_records_each_devices_endpoint_key_and_reads_older_registries() {
        let _unpin = Unpin;
        let start = 1_960_000_000;
        at(start);
        let dir = private();
        let mut state = open(dir.path());
        let (_, public) = device_key();
        state.open_window().unwrap();
        let request = state
            .request_window(&public, "Pixel", DeviceClass::Phone)
            .unwrap();
        state.approve_pending(&request.id).unwrap();
        let PollState::Approved(cookie) = state.poll_window(&request.id) else {
            panic!("approved pairing");
        };
        let id = state.identity(&cookie).unwrap();
        assert!(state.relay_endpoint_ids().is_empty());

        let mut changes = state.changed.subscribe();
        changes.mark_unchanged();
        let first = "a".repeat(64);
        state.note_endpoint(&id, &first);
        assert!(
            changes.has_changed().unwrap(),
            "a new key wakes the vouching"
        );
        assert_eq!(state.relay_endpoint_ids(), std::slice::from_ref(&first));
        changes.mark_unchanged();
        state.note_endpoint(&id, &first);
        assert!(
            !changes.has_changed().unwrap(),
            "the same key changes nothing"
        );
        // A new key replaces the old one, and survives a restart.
        let second = "b".repeat(64);
        state.note_endpoint(&id, &second);
        assert_eq!(
            open(dir.path()).relay_endpoint_ids(),
            std::slice::from_ref(&second)
        );
        // Nothing is recorded for a device that is not paired.
        state.note_endpoint("unknown", &first);
        assert_eq!(state.relay_endpoint_ids(), std::slice::from_ref(&second));

        // A registry written by an older release has no key; one written
        // now still reads where the field is unknown.
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("remote.json")).unwrap()).unwrap();
        let mut row = saved["devices"][&id].clone();
        assert_eq!(row["endpoint"], second.as_str());
        row.as_object_mut().unwrap().remove("endpoint");
        let older: Registered = serde_json::from_value(row).unwrap();
        assert_eq!(older.endpoint, None);
        #[derive(Deserialize)]
        struct OlderRegistered {
            device: Device,
            token_hash: String,
        }
        let read: OlderRegistered = serde_json::from_value(saved["devices"][&id].clone()).unwrap();
        assert_eq!(read.device.id, id);
        assert!(!read.token_hash.is_empty());

        // A device no longer in use is not vouched for under the default 30-day expiry.
        at(start + INACTIVE + 1);
        assert!(state.relay_endpoint_ids().is_empty());
    }

    #[test]
    fn devices_paired_through_tailscale_are_dropped_on_load_and_listed_for_repairing() {
        use crate::admin::WorkerGrant;
        let _unpin = Unpin;
        let start = 1_960_000_000;
        at(start);
        let dir = private();
        let registered = |id: &str, label: &str, class, login: &str| Registered {
            last_seen: 0,
            terminal_generation: 0,
            device: Device {
                class,
                worker: (class == DeviceClass::Host).then(|| WorkerGrant {
                    source: SOURCE.into(),
                    may_launch: true,
                    may_sync_memory: true,
                    may_manage_routines: false,
                    may_accept_moves: true,
                    may_run_commands: false,
                    ceiling: ox_desk_core::modes::Level::Yolo,
                }),
                terminal: false,
                id: id.into(),
                label: label.into(),
                login: login.into(),
                last_used: start,
                paired_at: None,
                client: Default::default(),
                push_alerts: false,
            },
            token_hash: digest(id),
            key: "fixture-key".into(),
            push_preferences: Preferences::default(),
            approval_actions: false,
            endpoint: None,
            commands_only: false,
        };
        let tailscale = "me@example.test";
        let disk = Disk {
            devices: HashMap::from([
                (
                    "p".into(),
                    registered("p", "Old phone", DeviceClass::Phone, tailscale),
                ),
                (
                    "d".into(),
                    registered("d", "Old laptop", DeviceClass::Desktop, tailscale),
                ),
                (
                    "k".into(),
                    registered("k", "Key phone", DeviceClass::Phone, LOGIN),
                ),
            ]),
            iroh: true,
            iroh_known: true,
            ..Disk::default()
        };
        write_registry(dir.path(), "remote.json", &disk).unwrap();
        let workers = WorkerDisk {
            origin: Some("https://studio.tail1234.ts.net:8443".into()),
            devices: HashMap::from([(
                "w".into(),
                registered("w", "Old studio", DeviceClass::Host, tailscale),
            )]),
        };
        write_registry(dir.path(), "incoming-worker-hosts.json", &workers).unwrap();

        let legacy = |s: &State| {
            let mut rows: Vec<_> = s
                .reply(None)
                .legacy_tailscale
                .into_iter()
                .map(|l| (l.label, l.class))
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows
        };
        let s = open(dir.path());
        let reply = s.reply(None);
        assert_eq!(
            reply
                .devices
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>(),
            ["k"]
        );
        assert!(reply.worker_hosts.is_empty());
        let dropped = vec![
            ("Old laptop".to_owned(), DeviceClass::Desktop),
            ("Old phone".to_owned(), DeviceClass::Phone),
            ("Old studio".to_owned(), DeviceClass::Host),
        ];
        assert_eq!(legacy(&s), dropped);
        assert_eq!(s.identity(&"k".repeat(43)), None, "not this token");
        for file in ["remote.json", "incoming-worker-hosts.json"] {
            let text = fs::read_to_string(dir.path().join(file)).unwrap();
            assert!(
                !text.contains(r#""login":"me@example.test""#),
                "{file}: {text}"
            );
        }
        // The note outlives a restart.
        let mut s = {
            drop(s);
            open(dir.path())
        };
        assert_eq!(legacy(&s), dropped);

        // Pairing a phone again replaces the note for one dropped phone.
        let (key, public) = device_key();
        let code = long_code(&s.invite(Grants::DEVICE).unwrap());
        s.pair(
            &code,
            &public,
            &sign(&key, &code),
            "New phone",
            DeviceClass::Phone,
        )
        .unwrap();
        assert_eq!(legacy(&s), [dropped[0].clone(), dropped[2].clone()]);
        assert_eq!(
            legacy(&open(dir.path())),
            [dropped[0].clone(), dropped[2].clone()]
        );

        // The note goes when an unused pairing would have expired.
        at(start + INACTIVE - 1);
        assert_eq!(legacy(&open(dir.path())).len(), 2);
        at(start + INACTIVE);
        assert!(legacy(&open(dir.path())).is_empty());
        assert!(legacy(&State::load(dir.path()).unwrap()).is_empty());
    }

    #[test]
    fn new_invitations_use_the_scheme_for_the_selected_relay() {
        use crate::relay::{self, Choice, Edit};

        let dir = private();
        let mut state = open(dir.path());
        let invite = state.invite(Grants::DEVICE).unwrap();
        #[derive(serde::Deserialize)]
        struct PreviousPairing {
            url: String,
            qr_svg: String,
        }
        let previous =
            serde_json::from_value::<PreviousPairing>(serde_json::to_value(&invite).unwrap())
                .unwrap();
        assert!(previous.url.starts_with("iroh://"));
        assert!(previous.qr_svg.contains("<svg"));
        assert!(invite.sharing_url().starts_with("ox://"));
        let legacy = crate::phone_link::parse_invitation(&previous.url, "").unwrap();
        let branded = crate::phone_link::parse_invitation(invite.sharing_url(), "").unwrap();
        assert_eq!(legacy.origin, address());
        assert_eq!(legacy.origin, branded.origin);
        assert_eq!(legacy.code, branded.code);

        relay::apply(
            dir.path(),
            Edit::Use {
                choice: Choice::Public,
            },
        )
        .unwrap();
        let invite = state.invite(Grants::DEVICE).unwrap();
        assert!(invite.share.is_none());
        assert!(invite.sharing_url().starts_with("iroh://"));
        assert_eq!(
            crate::phone_link::parse_invitation(invite.sharing_url(), "")
                .unwrap()
                .origin,
            address(),
        );

        relay::apply(
            dir.path(),
            Edit::Set {
                url: "https://relay.example.com".to_owned(),
                gate: "https://gate.example.com".to_owned(),
                token: "fixture-operator-token".to_owned(),
            },
        )
        .unwrap();
        assert!(
            state
                .invite(Grants::DEVICE)
                .unwrap()
                .sharing_url()
                .starts_with("iroh://")
        );
    }

    #[test]
    fn identity_one_time_challenges_and_device_recovery() {
        let dir = private();
        let mut s = open(dir.path());
        let invite = s.invite(Grants::DEVICE).unwrap();
        assert!(invite.qr_svg.contains("<svg"));
        assert!(invite.url.starts_with(&format!("{}/#pair=", address())));
        let code = long_code(&invite);
        let (key, public) = device_key();
        let (other, _) = device_key();
        // A signature by another key than the one enrolled is refused.
        assert!(
            s.pair(
                &code,
                &public,
                &sign(&other, &code),
                "Phone",
                DeviceClass::Phone
            )
            .is_none()
        );
        let cookie = s
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Phone",
                DeviceClass::Phone,
            )
            .unwrap();
        assert!(
            s.pair(
                &code,
                &public,
                &sign(&key, &code),
                "Replay",
                DeviceClass::Phone
            )
            .is_none()
        );
        let contents = fs::read_to_string(dir.path().join("remote.json")).unwrap();
        assert!(!contents.contains(&cookie) && !contents.contains(&code));
        let mut s = open(dir.path());
        let id = s.identity(&cookie).unwrap();
        assert!(s.identity(&"x".repeat(43)).is_none());
        let nonce = s.challenge(&id, Purpose::Connect, None).unwrap();
        assert!(!s.prove(&id, Purpose::Terminal, &nonce, &sign(&key, &nonce)));
        let nonce = s.challenge(&id, Purpose::Connect, None).unwrap();
        let signed = sign(&key, &nonce);
        assert!(s.prove(&id, Purpose::Connect, &nonce, &signed));
        assert!(!s.prove(&id, Purpose::Connect, &nonce, &signed));
        let request = r#"{"action":"read_rows"}"#;
        let nonce = s.challenge(&id, Purpose::Settings, None).unwrap();
        let signed = sign(&key, &format!("{nonce}.{}", digest(request)));
        assert!(!s.prove_settings(&id, &nonce, &signed, r#"{"action":"read_advanced"}"#));
        let nonce = s.challenge(&id, Purpose::Settings, None).unwrap();
        let signed = sign(&key, &format!("{nonce}.{}", digest(request)));
        assert!(s.prove_settings(&id, &nonce, &signed, request));
        assert!(!s.prove_settings(&id, &nonce, &signed, request));
        let invitation = s.device_invite(&id, Grants::DEVICE).unwrap();
        let pending_code = long_code(&invitation);
        let next = s.challenge(&id, Purpose::Connect, None).unwrap();
        s.revoke(&id).unwrap();
        assert!(
            s.pair(
                &pending_code,
                &public,
                &sign(&key, &pending_code),
                "Withdrawn invitation",
                DeviceClass::Phone
            )
            .is_none()
        );
        assert!(!s.prove(&id, Purpose::Connect, &next, &sign(&key, &next)));
        assert!(s.identity(&cookie).is_none());
    }
    #[test]
    fn legacy_web_push_state_keeps_pairings_and_native_alert_preferences() {
        use crate::push::Preference;
        use ox_desk_core::host_protocol::NotificationKind;

        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        let (cookie, phone) = state
            .register(
                &public,
                "Phone",
                DeviceClass::Phone,
                false,
                (None, false),
                Default::default(),
            )
            .unwrap();
        let (_, second) = state
            .register(
                &public,
                "Second phone",
                DeviceClass::Phone,
                false,
                (None, false),
                Default::default(),
            )
            .unwrap();
        state
            .push_preferences(
                &phone,
                Some(PreferenceEdit {
                    event: Preference::Finished,
                    value: false,
                }),
            )
            .unwrap();
        state.approval_actions(&phone, Some(true)).unwrap();

        let path = dir.path().join("remote.json");
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        legacy["vapid"] = serde_json::json!("old-browser-signing-key");
        legacy["devices"][&phone]["push"] = serde_json::json!({
            "endpoint": "https://push.example.test/old",
            "keys": {"p256dh": "old-browser-key", "auth": "old-browser-auth"}
        });
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        let mut state = open(dir.path());
        assert_eq!(state.identity(&cookie).as_deref(), Some(phone.as_str()));
        let nonce = state.challenge(&phone, Purpose::Connect, None).unwrap();
        assert!(state.prove(&phone, Purpose::Connect, &nonce, &sign(&key, &nonce)));
        assert_eq!(state.approval_actions(&phone, None).unwrap(), Some(true));
        assert!(!state.push_preferences(&phone, None).unwrap().subscribed);
        let finished = Event::Session(NotificationKind::Finished);
        assert!(!state.allows_push(&phone, finished));
        assert!(state.allows_push(&second, finished));

        state
            .push_preferences(
                &phone,
                Some(PreferenceEdit {
                    event: Preference::Enabled,
                    value: false,
                }),
            )
            .unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved.get("vapid").is_none());
        assert!(saved["devices"][&phone].get("push").is_none());
        let state = State::load(dir.path()).unwrap();
        assert!(!state.allows_push(&phone, Event::Session(NotificationKind::Approval)));
        assert!(state.allows_push(&second, finished));
    }

    #[test]
    fn notification_action_opt_in_belongs_to_one_live_phone_pairing() {
        let dir = private();
        let mut state = open(dir.path());
        let mut register = |label, class| {
            state
                .register(
                    "fixture-key",
                    label,
                    class,
                    false,
                    (None, false),
                    ClientIdentity::default(),
                )
                .unwrap()
                .1
        };
        let phone = register("Phone", DeviceClass::Phone);
        let other = register("Second phone", DeviceClass::Phone);
        let desktop = register("Desktop", DeviceClass::Desktop);
        assert!(
            serde_json::to_value(&state.disk.devices[&phone])
                .unwrap()
                .get("approval_actions")
                .is_none()
        );
        assert_eq!(state.approval_actions(&phone, None).unwrap(), Some(false));
        assert_eq!(state.approval_actions(&desktop, Some(true)).unwrap(), None);
        assert_eq!(
            state.approval_actions(&phone, Some(true)).unwrap(),
            Some(true)
        );
        assert_eq!(state.approval_actions(&other, None).unwrap(), Some(false));

        let mut restored = open(dir.path());
        assert_eq!(restored.approval_actions(&phone, None).unwrap(), Some(true));
        assert_eq!(
            restored.approval_actions(&other, None).unwrap(),
            Some(false)
        );
        assert_eq!(restored.approval_actions(&desktop, None).unwrap(), None);
        assert_eq!(
            restored.approval_actions(&phone, Some(false)).unwrap(),
            Some(false)
        );
        let mut restored = open(dir.path());
        assert_eq!(
            restored.approval_actions(&phone, None).unwrap(),
            Some(false)
        );
        restored.revoke(&phone).unwrap();
        assert_eq!(restored.approval_actions(&phone, Some(true)).unwrap(), None);
    }

    #[test]
    fn a_pairing_window_admits_a_device_only_after_the_operator_accepts() {
        let _unpin = Unpin;
        let start = 1_950_000_000;
        at(start);
        let dir = private();
        let mut s = open(dir.path());
        let (_, public) = device_key();

        // Closed by default: the window is an explicit operator action.
        assert!(s.window().is_none());
        assert!(
            s.request_window(&public, "Phone", DeviceClass::Phone)
                .is_none()
        );

        let window = s.open_window().unwrap();
        assert_eq!(window.expires_at, start + PAIR_TTL);
        let request = s
            .request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        // Asking grants nothing: no device exists until the operator accepts.
        assert!(s.pending().iter().any(|p| p.id == request.id));
        assert!(!s.pending()[0].approved);
        assert!(matches!(s.poll_window(&request.id), PollState::Pending));
        assert!(s.reply(None).devices.is_empty());
        s.approve_pending(&request.id).unwrap();
        assert!(s.pending()[0].approved);
        let PollState::Approved(cookie) = s.poll_window(&request.id) else {
            panic!("an accepted request must hand over the credential once");
        };
        let id = s.identity(&cookie).unwrap();
        assert!(s.alive(&id));
        assert!(s.pending().is_empty());
        assert_eq!(s.reply(None).window.unwrap().paired, 1);

        // A declined request never becomes a device.
        let refused = s
            .request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        let before = s.reply(None).devices.len();
        s.deny_pending(&refused.id);
        assert!(matches!(s.poll_window(&refused.id), PollState::Unknown));
        assert_eq!(s.reply(None).devices.len(), before);

        // A worker link needs a source.
        assert!(
            s.request_window(
                &public,
                "Worker",
                Enrollment {
                    class: DeviceClass::Host,
                    client: Default::default(),
                    source: None
                }
            )
            .is_none()
        );
        let link = s.request_window(&public, "Worker", worker()).unwrap();
        s.approve_pending(&link.id).unwrap();
        let PollState::Approved(token) = s.poll_window(&link.id) else {
            panic!("accepted worker request");
        };
        let worker_id = s.identity(&token).unwrap();
        assert_eq!(s.device_class(&worker_id), Some(DeviceClass::Host));
        assert!(s.worker_grant(&worker_id).unwrap().may_launch);

        // Declining after accepting withdraws the device it registered.
        let accepted = s
            .request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        assert!(s.approve_pending(&accepted.id).is_some());
        let before = s.reply(None).devices.len();
        s.deny_pending(&accepted.id);
        assert_eq!(s.reply(None).devices.len(), before - 1);
        assert!(s.pending().iter().all(|p| p.id != accepted.id));
        // A client that stops waiting withdraws its own request the same way.
        let abandoned = s
            .request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        s.approve_pending(&abandoned.id).unwrap();
        let before = s.reply(None).devices.len();
        s.cancel_window(&abandoned.id);
        assert_eq!(s.reply(None).devices.len(), before - 1);
        assert!(matches!(s.poll_window(&abandoned.id), PollState::Unknown));

        // Closing the window ends new requests, and expiry ends pending ones.
        s.close_window();
        assert!(s.window().is_none());
        assert!(
            s.request_window(&public, "Phone", DeviceClass::Phone)
                .is_none()
        );
        s.open_window().unwrap();
        let late = s
            .request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        // Requests abandoned by devices expire long before the window does,
        // and eight of them must not keep it full.
        at(start + PENDING_TTL + 1);
        for _ in 0..PENDING_MAX {
            s.request_window(&public, "Phone", DeviceClass::Phone)
                .unwrap();
        }
        assert!(
            s.request_window(&public, "Phone", DeviceClass::Phone)
                .is_none(),
            "the queue is full until the stale ones expire"
        );
        at(start + 3 * PENDING_TTL);
        // The window from `start` has expired too; a fresh one must not
        // inherit the abandoned queue.
        s.open_window().unwrap();
        assert!(
            s.request_window(&public, "Phone", DeviceClass::Phone)
                .is_some(),
            "expired requests must not block the window"
        );
        at(start + 10 * PAIR_TTL);
        assert!(s.window().is_none());
        assert!(matches!(s.poll_window(&late.id), PollState::Unknown));

        // Turning remote access off withdraws the window and every request
        // it queued.
        at(start);
        s.open_window().unwrap();
        s.request_window(&public, "Phone", DeviceClass::Phone)
            .unwrap();
        s.set_iroh(None).unwrap();
        assert!(s.window().is_none() && s.pending().is_empty());
        assert!(s.open_window().is_err());
    }
    #[test]
    fn a_replacement_worker_link_keeps_the_receivers_restrictions_for_its_source() {
        use ox_desk_core::modes::Level;
        let dir = private();
        let mut s = open(dir.path());
        let (_, public) = device_key();
        s.open_window().unwrap();
        let link = s.request_window(&public, "Laptop", worker()).unwrap();
        s.approve_pending(&link.id).unwrap();
        let PollState::Approved(token) = s.poll_window(&link.id) else {
            panic!("accepted request");
        };
        let id = s.identity(&token).unwrap();
        // The receiver narrows the link and turns memory sync off.
        s.update(|d| {
            let grant = d
                .devices
                .get_mut(&id)
                .unwrap()
                .device
                .worker
                .as_mut()
                .unwrap();
            grant.may_launch = false;
            grant.may_sync_memory = false;
            grant.ceiling = Level::Read;
        })
        .unwrap();
        let same = s
            .worker_grant_for(SOURCE, crate::admin::WORKER_HOST)
            .unwrap();
        assert!(!same.may_launch && !same.may_sync_memory && same.may_accept_moves);
        assert_eq!(same.ceiling, Level::Read);
        // Another source host starts from the defaults.
        let other = s
            .worker_grant_for(
                "11111111-1111-4111-8111-111111111111",
                crate::admin::WORKER_HOST,
            )
            .unwrap();
        assert!(other.may_launch && other.may_sync_memory && other.may_accept_moves);
        assert_eq!(other.ceiling, Level::Yolo);
        // This host is never its own worker source.
        assert!(
            s.worker_grant_for(HOST_ID, crate::admin::WORKER_HOST)
                .is_none()
        );
    }
    #[test]
    fn worker_links_keep_their_own_role_and_grant_through_restart_and_repair() {
        use ox_desk_core::modes::Level;
        let tmp = private();
        let mut state = open(tmp.path());
        let (key, public) = device_key();
        let redeem = |state: &mut State, code: &str, message: &str| {
            state.pair(code, &public, &sign(&key, message), "Studio", worker())
        };
        let worker_only = Grants {
            worker: true,
            ..Grants::NONE
        };
        let operator = state
            .invite(Grants {
                terminal: true,
                ..Grants::DEVICE
            })
            .unwrap();
        let op = operator.short_code.unwrap();
        assert!(redeem(&mut state, &op, &format!("{op}.host.{SOURCE}")).is_none());
        let invite = state.invite(worker_only).unwrap().short_code.unwrap();
        assert!(
            state
                .pair(
                    &invite,
                    &public,
                    &sign(&key, &invite),
                    "Operator",
                    DeviceClass::Desktop
                )
                .is_none()
        );
        assert!(redeem(&mut state, &invite, &invite).is_none());
        let token = redeem(&mut state, &invite, &format!("{invite}.host.{SOURCE}")).unwrap();
        let id = state.identity(&token).unwrap();
        for purpose in [Purpose::Connect, Purpose::Settings, Purpose::Terminal] {
            assert!(state.challenge(&id, purpose, None).is_none());
        }
        assert!(state.terminal_grant(&id, true).is_err());
        let original = state.worker_grant(&id).unwrap().clone();
        assert_eq!(original.ceiling, Level::Yolo);
        assert!(
            original.may_sync_memory && original.may_accept_moves,
            "a new link starts with memory sync and session moves on"
        );
        state
            .edit_worker(&id, &original, true, Level::Yolo, Some(false), None)
            .unwrap();
        let granted = state.worker_grant(&id).unwrap().clone();
        assert!(!granted.may_sync_memory && granted.may_accept_moves && granted.may_launch);
        // `None` leaves the memory grant alone while other access changes.
        state
            .edit_worker(&id, &granted, false, Level::Read, None, None)
            .unwrap();
        let restricted = state.worker_grant(&id).unwrap().clone();
        assert!(!restricted.may_sync_memory && !restricted.may_launch);
        assert!(
            state
                .edit_worker(&id, &original, true, Level::Yolo, None, None)
                .is_err()
        );
        let stored: serde_json::Value =
            serde_json::from_slice(&fs::read(tmp.path().join("remote.json")).unwrap()).unwrap();
        assert!(stored["devices"].as_object().unwrap().is_empty());
        assert!(stored.get("worker_hosts").is_none());
        let workers = fs::read_to_string(tmp.path().join("incoming-worker-hosts.json")).unwrap();
        assert!(workers.contains(&id));
        assert!(workers.contains(r#""origin":"iroh""#), "{workers}");
        // Simulate an older release rewriting its operator-only settings.
        write_registry(tmp.path(), "remote.json", &stored).unwrap();
        state
            .update(|disk| {
                disk.devices.get_mut(&id).unwrap().device.last_used = now() - 2 * INACTIVE
            })
            .unwrap();
        let mut restored = open(tmp.path());
        assert_eq!(restored.identity(&token), Some(id.clone()));
        let challenge = restored.challenge(&id, Purpose::Worker, None).unwrap();
        let signature = sign(&key, &format!("{challenge}.{}", digest("info")));
        assert!(!restored.prove_worker(&id, &challenge, &signature, "revoke_self"));
        let challenge = restored.challenge(&id, Purpose::Worker, None).unwrap();
        let signature = sign(&key, &format!("{challenge}.{}", digest("info")));
        assert!(restored.prove_worker(&id, &challenge, &signature, "info"));
        assert!(!restored.prove_worker(&id, &challenge, &signature, "info"));
        let next = restored.invite(worker_only).unwrap().short_code.unwrap();
        let fresh = redeem(&mut restored, &next, &format!("{next}.host.{SOURCE}")).unwrap();
        let replacement = restored.identity(&fresh).unwrap();
        assert_eq!(
            restored.worker_grant(&replacement),
            restored.worker_grant(&id)
        );
        restored.revoke(&id).unwrap();
        assert!(restored.identity(&token).is_none());
        assert!(restored.worker_grant(&replacement).is_some());
    }

    #[test]
    fn timed_worker_pause_survives_a_partial_write_and_an_older_registry_writer() {
        use crate::devices::PauseLength;
        let _unpin = Unpin;
        let start = 1_900_000_000;
        at(start);
        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        let invite = state
            .invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let token = state
            .pair(
                &invite,
                &public,
                &sign(&key, &format!("{invite}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();
        let id = state.identity(&token).unwrap();
        let first = state.worker_grant(&id).unwrap().clone();
        assert!(first.may_launch);
        let (mut staged, paused) = state
            .prepare_worker_pause(&id, None, Some(PauseLength::Hour))
            .unwrap();
        assert_eq!(paused.unwrap().until, Some(start + 3600));
        // The intent reached disk but the legacy grant did not change.
        let plan = staged.take_plan();
        let (name, data) = &plan.files[0];
        assert_eq!(*name, PAUSES);
        write_registry_bytes(dir.path(), name, data).unwrap();
        drop(state);
        let mut recovered = open(dir.path());
        assert!(!recovered.worker_grant(&id).unwrap().may_launch);
        assert_eq!(recovered.host_pause(&id), paused);
        // An older binary reads and rewrites the incoming registry. The old
        // reader sees launches disabled and has no pause fields to rewrite.
        let old: WorkerDisk =
            read_registry(&dir.path().join("incoming-worker-hosts.json")).unwrap();
        assert!(!old.devices[&id].device.worker.as_ref().unwrap().may_launch);
        write_registry(dir.path(), "incoming-worker-hosts.json", &old).unwrap();
        assert_eq!(open(dir.path()).host_pause(&id), paused);
        let replacement = recovered
            .invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let credential = recovered
            .pair(
                &replacement,
                &public,
                &sign(&key, &format!("{replacement}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();
        let new_id = recovered.identity(&credential).unwrap();
        assert_eq!(recovered.host_pause(&new_id), paused);
        recovered.revoke(&id).unwrap();
        assert_eq!(recovered.next_pause_expiry().unwrap().2.as_secs(), 3600);
        let id = new_id;
        at(start + 3600);
        assert!(recovered.next_pause_expiry().unwrap().2.is_zero());
        let (mut staged, after) = recovered.prepare_worker_pause(&id, paused, None).unwrap();
        assert!(after.is_none());
        staged.take_plan().write_to_disk().unwrap();
        recovered.commit_update(staged);
        assert_eq!(recovered.worker_grant(&id).unwrap(), &first);
        assert!(open(dir.path()).host_pause(&id).is_none());
    }

    #[test]
    fn isolated_project_check_closes_legacy_grants_and_clear_does_not_restore_them() {
        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        let invite = state
            .invite(Grants {
                worker: true,
                commands: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let token = state
            .pair(
                &invite,
                &public,
                &sign(&key, &format!("{invite}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();
        let id = state.identity(&token).unwrap();
        let original = state.worker_grant(&id).unwrap();
        assert!(original.may_launch && original.may_run_commands);
        let (mut temporary, pause) = state
            .prepare_worker_pause(&id, None, Some(crate::devices::PauseLength::Hour))
            .unwrap();
        temporary.take_plan().write_to_disk().unwrap();
        state.commit_update(temporary);
        assert_eq!(state.host_pause(&id), pause);
        let rule = crate::devices::ProjectCheck {
            project: dir.path().join("approved"),
            label: "Approved".into(),
        };
        let mut update = state
            .prepare_project_check(&id, None, Some(rule.clone()))
            .unwrap();
        let plan = update.take_plan();
        assert_eq!(
            plan.files.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            [PAUSES, "incoming-worker-hosts.json", State::PROJECT_CHECKS]
        );
        for (index, (name, bytes)) in plan.files.iter().enumerate() {
            write_registry_bytes(dir.path(), name, bytes).unwrap();
            let recovered = open(dir.path());
            assert!(recovered.next_pause_expiry().is_none());
            assert!(!recovered.worker_grant(&id).unwrap().may_launch);
            assert_eq!(
                recovered.project_check(&id).unwrap().as_ref(),
                (index == 2).then_some(&rule)
            );
            if index == 0 {
                let (resume, _) = state.prepare_worker_pause(&id, pause, None).unwrap();
                assert!(
                    !resume.next_disk.devices[&id]
                        .device
                        .worker
                        .as_ref()
                        .unwrap()
                        .may_launch
                );
                assert!(state.inherited_worker_pause(SOURCE).is_none());
            }
        }
        state.commit_update(update);
        let legacy: WorkerDisk =
            read_registry(&dir.path().join("incoming-worker-hosts.json")).unwrap();
        let grant = legacy.devices[&id].device.worker.as_ref().unwrap();
        assert!(
            !grant.may_launch
                && !grant.may_run_commands
                && !grant.may_accept_moves
                && !grant.may_manage_routines
                && !grant.may_sync_memory
        );
        assert!(state.host_pause(&id).is_none());
        assert!(state.next_pause_expiry().is_none());
        assert!(state.prepare_command_access(&id, grant, true).is_err());
        assert!(
            state
                .prepare_edit_worker(&id, grant, true, grant.ceiling, None, None)
                .is_err()
        );
        let mut after_restart = open(dir.path());
        assert_eq!(
            after_restart.project_check(&id).unwrap(),
            Some(rule.clone())
        );
        let mut update = after_restart
            .prepare_project_check(&id, Some(rule), None)
            .unwrap();
        update.take_plan().write_to_disk().unwrap();
        after_restart.commit_update(update);
        assert_eq!(after_restart.worker_grant(&id), Some(grant));
        assert!(after_restart.project_check(&id).unwrap().is_none());
    }

    #[test]
    fn host_use_is_scoped_to_the_link_source_and_preserves_newer_fields() {
        use crate::devices::HostUse;
        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        let invite = state
            .invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let token = state
            .pair(
                &invite,
                &public,
                &sign(&key, &format!("{invite}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();
        let id = state.identity(&token).unwrap();
        let mut entries = serde_json::Map::new();
        entries.insert(
            SOURCE.into(),
            serde_json::json!({"future_field":{"enabled":true}}),
        );
        write_registry(dir.path(), "host-use.json", &entries).unwrap();
        let policy = HostUse {
            note: "Use for iOS builds".into(),
            by_name: true,
        };
        assert_eq!(state.host_use(SOURCE).unwrap(), HostUse::default());
        state
            .edit_host_use(&id, &HostUse::default(), policy.clone())
            .unwrap();
        assert_eq!(
            state.host_use("unrelated-source").unwrap(),
            HostUse::default()
        );
        assert_eq!(
            state
                .edit_host_use(&id, &HostUse::default(), HostUse::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            state.host_use_entries().unwrap()[SOURCE]["future_field"]["enabled"],
            true
        );
        let mut restarted = open(dir.path());
        assert_eq!(restarted.host_use(SOURCE).unwrap(), policy);
        restarted.revoke(&id).unwrap();
        assert!(
            restarted
                .edit_host_use(&id, &policy, HostUse::default())
                .is_err()
        );
    }

    #[test]
    fn manual_code_and_long_link_spend_one_desktop_invitation() {
        let dir = private();
        let mut state = open(dir.path());
        let invite = state.invite(Grants::DEVICE).unwrap();
        let short = invite.short_code.clone().unwrap().to_lowercase();
        let long = long_code(&invite);
        let (key, public) = device_key();
        let pair = |state: &mut State, code: &str| {
            state.pair(
                code,
                &public,
                &sign(&key, code),
                "Laptop",
                DeviceClass::Desktop,
            )
        };
        let token = pair(&mut state, &short).unwrap();
        assert!(pair(&mut state, &long).is_none());
        let restored = open(dir.path());
        let id = restored.identity(&token).unwrap();
        assert_eq!(restored.device_class(&id), Some(DeviceClass::Desktop));
        assert!(restored.terminal_generation(&id).is_none());
    }

    #[test]
    fn terminal_grants_reject_stale_challenges_and_do_not_transfer_to_repaired_devices() {
        let tmp = private();
        let mut state = open(tmp.path());
        let (key, public) = device_key();
        let register = |s: &mut State, invitation: Pairing| {
            let secret = long_code(&invitation);
            let cookie = s
                .pair(
                    &secret,
                    &public,
                    &sign(&key, &secret),
                    "Phone",
                    DeviceClass::Phone,
                )
                .unwrap();
            s.identity(&cookie).unwrap()
        };
        let invitation = state.invite(Grants::DEVICE).unwrap();
        let id = register(&mut state, invitation);
        assert!(state.terminal_generation(&id).is_none());
        state.terminal_grant(&id, true).unwrap();
        let old = state.terminal_generation(&id).unwrap();
        let nonce = state.challenge(&id, Purpose::Terminal, None).unwrap();
        state.terminal_grant(&id, false).unwrap();
        state.terminal_grant(&id, true).unwrap();
        assert_ne!(state.terminal_generation(&id).unwrap(), old);
        let request = r#"{"preset":"shell"}"#;
        let sig = sign(&key, &format!("{nonce}.{}", digest(request)));
        assert!(state.prove_terminal(&id, &nonce, &sig, request).is_none());
        let nonce = state.challenge(&id, Purpose::Terminal, None).unwrap();
        let sig = sign(&key, &format!("{nonce}.{}", digest(request)));
        assert!(
            state
                .prove_terminal(&id, &nonce, &sig, r#"{"preset":"claude-login"}"#)
                .is_none()
        );
        let nonce = state.challenge(&id, Purpose::Terminal, None).unwrap();
        let offered = r#"{"preset":"shell","protocols":{"versions":[2,3],"capabilities":["binary-viewport-rich-delta"]}}"#;
        let sig = sign(&key, &format!("{nonce}.{}", digest(offered)));
        let modified = offered.replace("[2,3]", "[2]");
        assert!(state.prove_terminal(&id, &nonce, &sig, &modified).is_none());

        let preauthorized = state
            .invite(Grants {
                terminal: true,
                ..Grants::DEVICE
            })
            .unwrap();
        let trusted = register(&mut state, preauthorized);
        assert!(state.terminal_generation(&trusted).is_some());
        let next = state.device_invite(&trusted, Grants::DEVICE).unwrap();
        let paired = register(&mut state, next);
        assert_ne!(id, paired);
        assert!(state.terminal_generation(&paired).is_none());
        assert!(state.terminal_generation(&id).is_some());
        state.revoke(&id).unwrap();
        assert!(state.terminal_generation(&id).is_none());
    }
    #[test]
    fn expired_invitations_and_inactive_devices_cannot_be_used() {
        let dir = private();
        let mut state = open(dir.path());
        let (key, public) = device_key();
        let invite = state.invite(Grants::DEVICE).unwrap();
        let secret = long_code(&invite);
        state.invites.get_mut(&digest(&secret)).unwrap().expires = now() - 1;
        assert_eq!(state.invitation_grants(&secret), None);
        assert!(
            state
                .pair(
                    &secret,
                    &public,
                    &sign(&key, &secret),
                    "Phone",
                    DeviceClass::Phone
                )
                .is_none()
        );
        let invitation = state.invite(Grants::DEVICE).unwrap();
        let secret = long_code(&invitation);
        let cookie = state
            .pair(
                &secret,
                &public,
                &sign(&key, &secret),
                "Phone",
                DeviceClass::Phone,
            )
            .unwrap();
        let id = state.identity(&cookie).unwrap();
        // While the key is off nothing is reachable; on again, it is.
        state.set_iroh(None).unwrap();
        assert!(state.identity(&cookie).is_none());
        assert!(state.invite(Grants::DEVICE).is_err());
        state.set_iroh(Some(address())).unwrap();
        assert_eq!(state.identity(&cookie).as_deref(), Some(id.as_str()));
        state
            .update(|disk| {
                let registration = disk.devices.get_mut(&id).unwrap();
                registration.device.last_used = now() - INACTIVE - 3;
                registration.last_seen = 0;
            })
            .unwrap();
        assert!(!state.active_device(&id));
        assert!(state.identity(&cookie).is_none());
        let reopened = State::load(dir.path()).unwrap();
        assert!(reopened.disk.devices.is_empty());
    }
    #[test]
    fn pairing_invitations_and_unused_pairings_expire_on_a_pinned_clock() {
        let _unpin = Unpin;
        const { assert!(PAIR_TTL <= 300, "invitations must stay short-lived") };
        assert_eq!(INACTIVE, 30 * 24 * 3600, "docs promise a 30-day expiry");
        let start = 1_900_000_000;
        at(start);
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        let pair = |s: &mut State, code: &str, label: &str| {
            s.pair(code, &public, &sign(&key, code), label, DeviceClass::Phone)
        };

        // An invitation expires exactly PAIR_TTL seconds after it is issued.
        let stale = s.invite(Grants::DEVICE).unwrap();
        assert_eq!(stale.expires_at, start + PAIR_TTL);
        let stale = long_code(&stale);
        at(start + PAIR_TTL);
        assert!(pair(&mut s, &stale, "Late").is_none());

        // A fresh invitation works once, one second before its deadline, then never again.
        let issued = start + PAIR_TTL;
        let fresh = long_code(&s.invite(Grants::DEVICE).unwrap());
        at(issued + PAIR_TTL - 1);
        let cookie = pair(&mut s, &fresh, "Phone").unwrap();
        assert!(pair(&mut s, &fresh, "Replay").is_none());
        let paired = issued + PAIR_TTL - 1;
        let id = s.identity(&cookie).unwrap();

        // By default, a pairing that is not used for 30 days expires, in memory and on reload.
        assert_eq!(s.inactive_expiry_days(), Some(30));
        at(paired + INACTIVE - 1);
        assert_eq!(s.identity(&cookie).as_deref(), Some(id.as_str()));
        at(paired + INACTIVE);
        assert!(s.identity(&cookie).is_none());
        assert!(!s.alive(&id));
        assert!(s.reply(None).devices.is_empty());
        assert!(State::load(dir.path()).unwrap().disk.devices.is_empty());

        // Explicitly disabling inactivity expiry (`None`) persists across reload and keeps
        // unused operator pairings valid past 30 days until revoked.
        s.set_inactive_expiry_days(None).unwrap();
        assert_eq!(s.inactive_expiry_days(), None);
        let reloaded = open(dir.path());
        assert_eq!(reloaded.inactive_expiry_days(), None);
        let never_code = long_code(&s.invite(Grants::DEVICE).unwrap());
        let never_cookie = pair(&mut s, &never_code, "Persistent Phone").unwrap();
        let never_id = s.identity(&never_cookie).unwrap();
        at(paired + 3 * INACTIVE);
        assert_eq!(
            s.identity(&never_cookie).as_deref(),
            Some(never_id.as_str())
        );
        assert!(s.alive(&never_id));
        assert_eq!(
            open(dir.path()).identity(&never_cookie).as_deref(),
            Some(never_id.as_str())
        );
        s.revoke(&never_id).unwrap();
        s.set_inactive_expiry_days(Some(30)).unwrap();
        at(paired + INACTIVE);

        // Use renews the window: a device used on day 29 survives past day 30.
        let fresh = long_code(&s.invite(Grants::DEVICE).unwrap());
        let cookie = pair(&mut s, &fresh, "Phone").unwrap();
        let id = s.identity(&cookie).unwrap();
        let paired = paired + INACTIVE;
        at(paired + 29 * 24 * 3600);
        assert!(s.active_device(&id));
        at(paired + 31 * 24 * 3600);
        assert_eq!(s.identity(&cookie).as_deref(), Some(id.as_str()));
    }
    /// Devices paired on the key survive restarts; turning the key off
    /// withdraws what was issued for it and shuts its devices out until it
    /// is on again.
    #[test]
    fn host_key_devices_outlive_restarts_and_turning_the_key_off() {
        let tmp = private();
        let (key, public) = device_key();
        let mut state = State::load(tmp.path()).unwrap();
        // Nothing is issued before the host answers on its key.
        assert!(state.invite(Grants::DEVICE).is_err());
        assert!(state.open_window().is_err());
        let first = state.iroh_key().unwrap();
        assert_eq!(
            state.iroh_key().unwrap(),
            first,
            "the host key is created once"
        );
        state.set_iroh(Some(address())).unwrap();

        let invite = state.invite(Grants::DEVICE).unwrap();
        assert_eq!(
            crate::pairing::iroh_origin(invite.url.split_once("/#pair=").unwrap().0),
            Some(address())
        );
        let code = invite.short_code.unwrap();
        let phone = state
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Phone",
                DeviceClass::Phone,
            )
            .unwrap();
        let phone_id = state.identity(&phone).unwrap();
        let worker_code = state
            .invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let host = state
            .pair(
                &worker_code,
                &public,
                &sign(&key, &format!("{worker_code}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();

        let mut state = State::load(tmp.path()).unwrap();
        assert!(state.iroh_enabled());
        assert!(
            state.identity(&phone).is_none(),
            "not before the listener runs"
        );
        state.set_iroh(Some(address())).unwrap();
        assert_eq!(state.identity(&phone).as_deref(), Some(phone_id.as_str()));
        assert!(state.identity(&host).is_some());

        // Turning the key off withdraws what was issued for it and shuts its
        // devices out.
        state.invite(Grants::DEVICE).unwrap();
        state.open_window().unwrap();
        state.set_iroh(None).unwrap();
        assert!(!state.iroh_enabled());
        assert!(state.window().is_none() && state.invites.is_empty());
        assert!(state.identity(&phone).is_none());
        assert!(!state.alive(&phone_id));
        // Off is not forgotten: a restart keeps it off and keeps the devices
        // paired on the key, which work again once the key is back on.
        let mut state = State::load(tmp.path()).unwrap();
        assert!(!state.iroh_enabled());
        assert!(state.identity(&host).is_none());
        state.set_iroh(Some(address())).unwrap();
        assert!(state.identity(&host).is_some());
        assert!(state.identity(&phone).is_some());
    }

    /// The worker hosts paired on the key stay registered while the key is
    /// off, across restarts.
    #[test]
    fn turning_the_host_key_off_keeps_its_worker_hosts_for_later() {
        let tmp = private();
        let (key, public) = device_key();
        let mut state = open(tmp.path());
        let code = state
            .invite(Grants {
                worker: true,
                ..Grants::NONE
            })
            .unwrap()
            .short_code
            .unwrap();
        let host = state
            .pair(
                &code,
                &public,
                &sign(&key, &format!("{code}.host.{SOURCE}")),
                "Studio",
                worker(),
            )
            .unwrap();
        state.set_iroh(None).unwrap();
        let mut state = State::load(tmp.path()).unwrap();
        assert!(!state.iroh_enabled());
        assert!(state.identity(&host).is_none());
        // A second restart while off must not lose it either.
        let mut again = State::load(tmp.path()).unwrap();
        again.set_iroh(Some(address())).unwrap();
        assert!(again.identity(&host).is_some());
        state.set_iroh(Some(address())).unwrap();
        assert!(state.identity(&host).is_some());
    }

    /// Commands are a third grant of a host link, beside workers and apart
    /// from a device's terminal access: neither implies the other.
    #[test]
    fn a_host_link_runs_commands_only_when_its_invitation_or_operator_says_so() {
        use crate::admin::{WORKER_HOST, host_invitation};
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        let link = |s: &mut State, grants: Grants| {
            let code = long_code(&s.invite(grants).unwrap());
            let message = format!("{code}.host.{SOURCE}");
            let token = s
                .pair(&code, &public, &sign(&key, &message), "Laptop", worker())
                .unwrap();
            (code, s.identity(&token).unwrap())
        };
        // A commands-only invitation: the desktop pairs as a device with no
        // terminal, the host link gets commands and no workers.
        let commands = host_invitation(false, true).unwrap();
        let (code, host) = link(&mut s, commands);
        let grant = s.worker_grant(&host).unwrap().clone();
        assert!(grant.may_run_commands);
        assert!(!grant.may_launch && !grant.may_sync_memory && !grant.may_accept_moves);
        assert!(!grant.may_manage_routines);
        assert!(s.terminal_generation(&host).is_none());
        assert!(s.may_run_commands(&host, Some(SOURCE)));
        assert!(!s.may_run_commands(&host, Some(HOST_ID)));
        assert_eq!(
            s.invitation_grants(&code),
            Some(commands),
            "device role left"
        );
        let desktop = s
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Laptop",
                DeviceClass::Desktop,
            )
            .and_then(|token| s.identity(&token))
            .unwrap();
        assert!(s.terminal_generation(&desktop).is_none());
        assert!(s.worker_grant(&desktop).is_none());
        assert_eq!(s.invitation_grants(&code), None, "every role redeemed");

        // A worker invitation gives no commands, and a later replacement key
        // for the same source does not inherit them.
        let (_, workers) = link(&mut s, WORKER_HOST);
        let grant = s.worker_grant(&workers).unwrap().clone();
        assert!(grant.may_launch && !grant.may_run_commands);
        // Both: launches and commands.
        let (_, both) = link(&mut s, host_invitation(true, true).unwrap());
        let grant = s.worker_grant(&both).unwrap();
        assert!(grant.may_launch && grant.may_run_commands);

        // The receiving operator turns commands off and on per link.
        let before = s.worker_grant(&host).unwrap().clone();
        s.command_access(&host, &before, false).unwrap();
        assert!(!s.may_run_commands(&host, None));
        let stale = s.command_access(&host, &before, true).unwrap_err();
        assert_eq!(stale.kind(), io::ErrorKind::AlreadyExists);
        let off = s.worker_grant(&host).unwrap().clone();
        s.command_access(&host, &off, true).unwrap();
        assert!(s.may_run_commands(&host, None));
        // It survives a restart, and a revoked link holds nothing.
        drop(s);
        let mut s = open(dir.path());
        assert!(s.may_run_commands(&host, Some(SOURCE)));
        s.revoke(&host).unwrap();
        assert!(!s.may_run_commands(&host, None));
        // A device never has a command grant, terminal or not.
        assert!(!s.may_run_commands(&desktop, None));
        let device = s.worker_grant(&desktop).cloned();
        assert!(device.is_none());
        assert!(s.command_access(&desktop, &off, true).is_err());
    }

    /// Whether a link's worker grants were ever given comes from the
    /// invitation it paired with, not from its command switch today.
    #[test]
    fn a_commands_only_link_never_restricts_later_worker_links_of_its_source() {
        use crate::admin::{WORKER_HOST, host_invitation};
        use ox_desk_core::modes::Level;
        let link = |s: &mut State, grants: Grants| {
            let (key, public) = device_key();
            let code = long_code(&s.invite(grants).unwrap());
            let message = format!("{code}.host.{SOURCE}");
            let token = s
                .pair(&code, &public, &sign(&key, &message), "Laptop", worker())
                .unwrap();
            s.identity(&token).unwrap()
        };
        let dir = private();
        let mut s = open(dir.path());
        // Commands only, then the operator turns commands off.
        let commands = link(&mut s, host_invitation(false, true).unwrap());
        let grant = s.worker_grant(&commands).unwrap().clone();
        s.command_access(&commands, &grant, false).unwrap();
        // The provenance is stored, so it holds after a restart too.
        drop(s);
        let mut s = open(dir.path());
        let workers = link(&mut s, WORKER_HOST);
        let grant = s.worker_grant(&workers).unwrap().clone();
        assert!(grant.may_launch && grant.may_sync_memory && grant.may_accept_moves);
        assert_eq!(grant.ceiling, Level::Yolo);
        assert!(!grant.may_run_commands);

        // The reverse: a worker link the operator restricted keeps restricting
        // its source after commands go on and off again, even with every
        // worker grant off.
        let dir = private();
        let mut s = open(dir.path());
        let restricted = link(&mut s, WORKER_HOST);
        let before = s.worker_grant(&restricted).unwrap().clone();
        s.edit_worker(
            &restricted,
            &before,
            false,
            Level::Write,
            Some(false),
            Some(false),
        )
        .unwrap();
        let before = s.worker_grant(&restricted).unwrap().clone();
        s.command_access(&restricted, &before, true).unwrap();
        let while_on = link(&mut s, WORKER_HOST);
        let grant = s.worker_grant(&while_on).unwrap().clone();
        assert!(!grant.may_launch && !grant.may_sync_memory && !grant.may_accept_moves);
        assert_eq!(grant.ceiling, Level::Write);
        s.revoke(&while_on).unwrap();
        let before = s.worker_grant(&restricted).unwrap().clone();
        s.command_access(&restricted, &before, false).unwrap();
        let after_off = link(&mut s, WORKER_HOST);
        let grant = s.worker_grant(&after_off).unwrap().clone();
        assert!(!grant.may_launch && !grant.may_sync_memory && !grant.may_accept_moves);
        assert_eq!(grant.ceiling, Level::Write);

        // A commands-only link the operator then gives worker access, and
        // restricts, restricts its source like any worker link.
        let dir = private();
        let mut s = open(dir.path());
        let commands = link(&mut s, host_invitation(false, true).unwrap());
        let before = s.worker_grant(&commands).unwrap().clone();
        s.edit_worker(&commands, &before, true, Level::Write, Some(false), None)
            .unwrap();
        drop(s);
        let mut s = open(dir.path());
        let later = link(&mut s, WORKER_HOST);
        let grant = s.worker_grant(&later).unwrap().clone();
        assert_eq!(grant.ceiling, Level::Write);
        assert!(!grant.may_sync_memory);
    }

    #[test]
    fn a_window_approval_and_a_device_without_a_terminal_grant_no_commands() {
        let dir = private();
        let mut s = open(dir.path());
        let (key, public) = device_key();
        s.open_window().unwrap();
        let pending = s.request_window(&public, "Studio", worker()).unwrap();
        s.approve_pending(&pending.id).unwrap();
        let PollState::Approved(token) = s.poll_window(&pending.id) else {
            panic!("approved");
        };
        let host = s.identity(&token).unwrap();
        let grant = s.worker_grant(&host).unwrap();
        assert!(grant.may_launch && !grant.may_run_commands);

        // A device passes on commands only when it holds terminal access.
        let code = long_code(&s.invite(Grants::DEVICE).unwrap());
        let phone = s
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Phone",
                DeviceClass::Phone,
            )
            .and_then(|token| s.identity(&token))
            .unwrap();
        let commands = crate::admin::host_invitation(false, true).unwrap();
        let refused = s.device_invite(&phone, commands).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        s.terminal_grant(&phone, true).unwrap();
        assert_eq!(s.device_invite(&phone, commands).unwrap().grants, commands);
    }

    #[test]
    fn deferred_use_flush_updates_reply_immediately_and_persists_on_flush() {
        let _unpin = Unpin;
        let start = 1_960_000_000;
        at(start);
        let dir = private();
        let mut s = open(dir.path());
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        s.enable_deferred_use_flush(tx);
        let (key, public) = device_key();
        let code = long_code(&s.invite(Grants::DEVICE).unwrap());
        let token = s
            .pair(
                &code,
                &public,
                &sign(&key, &code),
                "Phone",
                Enrollment {
                    class: DeviceClass::Phone,
                    source: None,
                    client: ClientIdentity::new(Some("iOS"), Some("1.0.0")),
                },
            )
            .unwrap();
        let id = s.identity(&token).unwrap();
        assert!(rx.try_recv().is_err());

        // Advance past the 60s checkpoint threshold and update client version.
        at(start + 120);
        let nonce = s
            .challenge(
                &id,
                Purpose::Connect,
                Some(ClientIdentity::new(Some("iOS"), Some("1.0.1"))),
            )
            .unwrap();
        assert!(s.prove(&id, Purpose::Connect, &nonce, &sign(&key, &nonce)));
        // Deferred: flush channel was signaled, reply sees the new values immediately,
        // and disk has not been rewritten synchronously on the caller's thread.
        assert!(rx.try_recv().is_ok());
        let live = &s.reply(None).devices[0];
        assert_eq!(live.last_used, start + 120);
        assert_eq!(live.client, ClientIdentity::new(Some("iOS"), Some("1.0.1")));
        let before_flush = open(dir.path());
        assert_eq!(before_flush.reply(None).devices[0].last_used, start);
        assert_eq!(
            before_flush.reply(None).devices[0].client,
            ClientIdentity::new(Some("iOS"), Some("1.0.0"))
        );

        // Flushing persists both last_used and client identity cleanly.
        s.flush_pending_use().unwrap();
        let after_flush = open(dir.path());
        let persisted = &after_flush.reply(None).devices[0];
        assert_eq!(persisted.last_used, start + 120);
        assert_eq!(
            persisted.client,
            ClientIdentity::new(Some("iOS"), Some("1.0.1"))
        );

        // Two-phase prepare -> write_to_disk -> commit preserves concurrent
        // `record_use` updates that arrive while `State` is unlocked during fsync.
        at(start + 240);
        let nonce2 = s
            .challenge(
                &id,
                Purpose::Connect,
                Some(ClientIdentity::new(Some("iOS"), Some("1.0.2"))),
            )
            .unwrap();
        assert!(s.prove(&id, Purpose::Connect, &nonce2, &sign(&key, &nonce2)));
        assert!(rx.try_recv().is_ok());
        let mut staged = s.prepare_pending_use_flush().unwrap().unwrap();
        let plan = staged.take_plan();

        // Simulate a concurrent request arriving while `plan.write_to_disk()` runs.
        at(start + 300);
        let nonce3 = s
            .challenge(
                &id,
                Purpose::Connect,
                Some(ClientIdentity::new(Some("iOS"), Some("1.0.3"))),
            )
            .unwrap();
        assert!(s.prove(&id, Purpose::Connect, &nonce3, &sign(&key, &nonce3)));
        let _ = rx.try_recv();

        plan.write_to_disk().unwrap();
        s.commit_update(staged);
        // Newer in-memory timestamp and pending update are preserved and re-queued.
        assert_eq!(s.reply(None).devices[0].last_used, start + 300);
        assert_eq!(
            s.reply(None).devices[0].client,
            ClientIdentity::new(Some("iOS"), Some("1.0.3"))
        );
        assert!(rx.try_recv().is_ok());
        s.flush_pending_use().unwrap();
        let final_persisted = &open(dir.path()).reply(None).devices[0];
        assert_eq!(final_persisted.last_used, start + 300);
        assert_eq!(
            final_persisted.client,
            ClientIdentity::new(Some("iOS"), Some("1.0.3"))
        );
    }
}
