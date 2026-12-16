//! Direct connections to an OX host by its public key.
//!
//! An iroh origin is `iroh://<host key>`. The key is the host's whole address:
//! the connection is encrypted to it end to end, so nobody on the path, a
//! relay included, can read the traffic or answer in the host's place. Each
//! request or socket is one QUIC stream carrying the same HTTP the Serve
//! origin carries, so the host's routes, device credentials and signed
//! requests are unchanged.
use std::{
    collections::HashMap,
    io,
    path::Path,
    pin::Pin,
    str::FromStr,
    sync::{Mutex, OnceLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One protocol version per incompatible change to what a stream carries.
pub(crate) const ALPN: &[u8] = b"ox/host/1";
/// The identity every request over iroh carries towards the host's device
/// registry. Every device paired today is recorded under it; a device
/// recorded under any other login paired through Tailscale and is dropped.
pub const LOGIN: &str = "ox-iroh";
const REPLY_LIMIT: usize = 64 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(12);
/// Give a previously paired host time to answer before asking its relay gate
/// for admission. The first signed request has the same deadline as the dial.
const ADMISSION_DELAY: Duration = Duration::from_secs(1);
/// iroh 1.6 decodes TXT attributes by splitting at every '='. Keep the
/// published user-data value free of a second delimiter.
pub(crate) const GATE_PREFIX: &str = "ox-gate:";
/// Reuse a successful admission across hosts using the same gate.
const SELF_ADMIT_EVERY: Duration = Duration::from_secs(10 * 60);
const ADMISSION_RETRY: Duration = Duration::from_secs(30);
const GATE_TIMEOUT: Duration = Duration::from_secs(8);
/// iroh keeps an idle connection alive with a packet every 5 seconds, each of
/// which the host acknowledges. A connection that has heard nothing for longer
/// than one such round is asked whether the host is still there.
const SILENT: Duration = Duration::from_millis(7500);
/// How long a host has to answer that question. A host that is reachable
/// answers within a round trip; the dial that replaces a dead connection
/// takes about as long as this wait.
const ANSWER: Duration = Duration::from_secs(3);
/// How often the wall clock is compared with the timer, to notice that the
/// machine slept: timers stop during sleep and the wall clock does not.
/// How long after connecting the addresses in use are saved a second time.
const DIRECT_PATH: Duration = Duration::from_secs(5);
const WAKE_CHECK: Duration = Duration::from_secs(2);
const WAKE_GAP: Duration = Duration::from_secs(4);

use crate::pairing::RelayBrand;
pub use crate::pairing::{IROH_SCHEME as SCHEME, iroh_origin as origin};

pub fn is_origin(input: &str) -> bool {
    input.starts_with(SCHEME)
}

#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) fn origin_of(id: EndpointId) -> String {
    format!("{SCHEME}{id}")
}

fn id(origin: &str) -> io::Result<EndpointId> {
    self::origin(origin)
        .and_then(|o| EndpointId::from_str(&o[SCHEME.len()..]).ok())
        .ok_or_else(|| io::Error::other("Invalid OX host key"))
}

/// A host's short name for people: the first eight characters of its key.
pub fn short_name(origin: &str) -> Option<&str> {
    origin.strip_prefix(SCHEME).and_then(|key| key.get(..8))
}

/// Where a host can be reached without asking the address lookup service.
/// Tests register it so that nothing leaves the machine.
#[cfg(any(test, feature = "fixture-transport"))]
static KNOWN: Mutex<Option<HashMap<EndpointId, EndpointAddr>>> = Mutex::new(None);

#[cfg(any(test, feature = "fixture-transport"))]
pub fn know(addr: EndpointAddr) {
    KNOWN
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(addr.id, addr);
}

fn address(id: EndpointId) -> EndpointAddr {
    #[cfg(any(test, feature = "fixture-transport"))]
    if let Some(addr) = KNOWN.lock().unwrap().as_ref().and_then(|m| m.get(&id)) {
        return addr.clone();
    }
    EndpointAddr::from(id)
}

/// Whether endpoints stay on this machine: tests, unless they ask for the
/// public network.
pub(crate) fn stays_local() -> bool {
    cfg!(any(test, feature = "fixture-transport")) && std::env::var_os("OX_IROH_PUBLIC").is_none()
}

/// The builder every OX endpoint starts from. Tests stay on the machine: no
/// relay, no address lookup, and no system DNS configuration lookup.
pub(crate) fn builder() -> iroh::endpoint::Builder {
    if stays_local() {
        Endpoint::builder(presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .dns_resolver(iroh::dns::DnsResolver::builder().disable_fallback().build())
    } else {
        Endpoint::builder(presets::N0)
    }
}

/// Run on the client runtime, which outlives every caller. The endpoint and
/// its connections are driven there, so a caller on a shorter-lived runtime
/// cannot take them down with it.
async fn on_runtime<T: Send + 'static>(
    work: impl Future<Output = io::Result<T>> + Send + 'static,
) -> io::Result<T> {
    crate::client::runtime()?
        .spawn(work)
        .await
        .map_err(io::Error::other)?
}

type KeySource = Box<dyn Fn() -> io::Result<[u8; 32]> + Send + Sync>;
static KEY_SOURCE: OnceLock<KeySource> = OnceLock::new();

/// Where this process keeps its endpoint key. Set once at startup, before
/// the first connection: Desktop, Mobile and the host each keep it with their
/// other private state. Without it the key is new on every start.
pub fn set_key_source(source: impl Fn() -> io::Result<[u8; 32]> + Send + Sync + 'static) {
    let _ = KEY_SOURCE.set(Box::new(source));
}

/// Read the endpoint key saved at `path`, or make and save one. The file is
/// private to this user (mode 0600). Two processes that create it at once
/// both end up with the one that was saved first.
pub fn load_or_create_key(path: &Path) -> io::Result<[u8; 32]> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    use std::{
        io::{Read as _, Write as _},
        os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    };
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Saved {
        key: String,
    }
    let read = |path: &Path| -> io::Result<[u8; 32]> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
            || meta.len() > 4096
        {
            return Err(io::Error::other(
                "The endpoint key file must be private to this user",
            ));
        }
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        let saved: Saved = serde_json::from_slice(&bytes)?;
        B64.decode(saved.key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| io::Error::other("The saved endpoint key is unreadable"))
    };
    match read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|_| io::Error::other("The endpoint key needs OS randomness"))?;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("The endpoint key needs a directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        &mut file,
        &Saved {
            key: B64.encode(key),
        },
    )?;
    file.flush()?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(key),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => read(path),
        Err(e) => Err(e.error),
    }
}

fn saved_key() -> Option<iroh::SecretKey> {
    let source = KEY_SOURCE.get()?;
    match source() {
        Ok(bytes) => Some(iroh::SecretKey::from_bytes(&bytes)),
        Err(e) => {
            eprintln!("OX: using a new endpoint key for this run: {e}");
            None
        }
    }
}

static ADDRESS_CACHE: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Where this process keeps the addresses its hosts were last reached at.
/// Set once at startup, before the first connection. With it, a dial starts
/// from the relay and the addresses that worked last time while the address
/// lookup service is asked, and still works when that service does not
/// answer. Without it the addresses are remembered for this run only.
///
/// The addresses are only where to look. A host is whoever holds its key, so
/// a wrong address reaches nobody.
pub fn set_address_cache(path: impl Into<std::path::PathBuf>) {
    let _ = ADDRESS_CACHE.set(path.into());
}

/// The addresses hosts were last reached at, as one of the endpoint's address
/// lookup services.
fn remembered() -> &'static iroh::address_lookup::MemoryLookup {
    static REMEMBERED: OnceLock<iroh::address_lookup::MemoryLookup> = OnceLock::new();
    REMEMBERED.get_or_init(|| iroh::address_lookup::MemoryLookup::with_provenance("ox-remembered"))
}

/// Hosts whose addresses are kept, and addresses kept for each.
const REMEMBERED_HOSTS: usize = 64;
const REMEMBERED_ADDRESSES: usize = 8;

/// The saved file: for each host key, where it was reached and when.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Addresses {
    hosts: std::collections::BTreeMap<String, Reached>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Reached {
    /// Relay URLs and `ip:port` socket addresses.
    at: Vec<String>,
    /// Seconds since the Unix epoch.
    seen: u64,
}

fn read_addresses(path: &Path) -> Addresses {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(1 << 20).read_to_end(&mut bytes))
        .ok()
        .and_then(|_| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn load_addresses(path: &Path, into: &iroh::address_lookup::MemoryLookup) {
    for (key, reached) in read_addresses(path).hosts {
        let Ok(id) = EndpointId::from_str(&key) else {
            continue;
        };
        let addrs = reached
            .at
            .iter()
            .take(REMEMBERED_ADDRESSES)
            .filter_map(|at| {
                at.parse()
                    .map(iroh::TransportAddr::Ip)
                    .ok()
                    .or_else(|| at.parse().map(iroh::TransportAddr::Relay).ok())
            });
        into.set_endpoint_info(EndpointAddr::from_parts(id, addrs));
    }
}

fn save_addresses(path: &Path, id: EndpointId, at: Vec<String>) -> io::Result<()> {
    use std::io::Write as _;
    // One save at a time: two that read the file together would each write
    // it back without the other's host.
    static SAVING: Mutex<()> = Mutex::new(());
    let _saving = SAVING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut saved = read_addresses(path);
    let seen = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    saved.hosts.insert(id.to_string(), Reached { at, seen });
    while saved.hosts.len() > REMEMBERED_HOSTS {
        let oldest = saved
            .hosts
            .iter()
            .min_by_key(|(_, reached)| reached.seen)
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else { break };
        saved.hosts.remove(&oldest);
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("The address file needs a directory"))?;
    // A temporary file is private to this user (mode 0600).
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &saved)?;
    file.flush()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Remember where this host is reached: its relay, and the addresses in use.
async fn remember(endpoint: &Endpoint, id: EndpointId) {
    use iroh::{TransportAddr, endpoint::TransportAddrUsage};
    let Some(info) = endpoint.remote_info(id).await else {
        return;
    };
    let addrs: Vec<TransportAddr> = info
        .addrs()
        .filter(|addr| match addr.addr() {
            TransportAddr::Relay(_) => true,
            TransportAddr::Ip(_) => matches!(addr.usage(), TransportAddrUsage::Active),
            _ => false,
        })
        .map(|addr| addr.addr().clone())
        .take(REMEMBERED_ADDRESSES)
        .collect();
    if addrs.is_empty() {
        return;
    }
    let at = addrs
        .iter()
        .filter_map(|addr| match addr {
            TransportAddr::Relay(url) => Some(url.to_string()),
            TransportAddr::Ip(socket) => Some(socket.to_string()),
            _ => None,
        })
        .collect();
    remembered().set_endpoint_info(EndpointAddr::from_parts(id, addrs));
    if let Some(path) = ADDRESS_CACHE.get() {
        let path = path.clone();
        let saved = tokio::task::spawn_blocking(move || save_addresses(&path, id, at)).await;
        if let Ok(Err(e)) = saved {
            eprintln!("OX: could not save where the host was reached: {e}");
        }
    }
}

/// This process's own endpoint. A device is known to a host by its pairing
/// credential and signing key; the endpoint key is what a relay admits, so it
/// is kept across starts when [`set_key_source`] says where.
async fn endpoint() -> io::Result<&'static Endpoint> {
    ENDPOINT
        .get_or_try_init(|| {
            on_runtime(async {
                let mut builder = builder().address_lookup(remembered().clone());
                if let Some(key) = saved_key() {
                    builder = builder.secret_key(key);
                }
                if let Some(path) = ADDRESS_CACHE.get() {
                    load_addresses(path, remembered());
                }
                let endpoint = builder.bind().await.map_err(io::Error::other)?;
                tokio::spawn(watch_for_wake());
                Ok(endpoint)
            })
        })
        .await
}
static ENDPOINT: tokio::sync::OnceCell<Endpoint> = tokio::sync::OnceCell::const_new();
/// Wakes every connection's watcher to ask its host for a sign of life now.
static CHECK: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Tell OX that this device's network may have changed: the app came to the
/// foreground, the machine woke, or the system reported a new network. iroh
/// looks for new paths, and each connection is checked at once, so one that
/// died is replaced within seconds and not after its requests time out.
/// Calling it when nothing changed costs one small request per host.
pub fn network_changed() {
    let Ok(runtime) = crate::client::runtime() else {
        return;
    };
    runtime.spawn(async {
        if let Some(endpoint) = ENDPOINT.get() {
            endpoint.network_change().await;
        }
        CHECK.notify_waiters();
    });
}

/// A machine that slept comes back with connections its hosts gave up on.
async fn watch_for_wake() {
    loop {
        let before = std::time::SystemTime::now();
        tokio::time::sleep(WAKE_CHECK).await;
        if before
            .elapsed()
            .is_ok_and(|passed| passed > WAKE_CHECK + WAKE_GAP)
        {
            network_changed();
        }
    }
}

/// The gate origin in a host's address record, when its value is an HTTPS
/// origin on a DNS name. Anything else is ignored.
pub(crate) fn gate_from_user_data(data: &str) -> Option<String> {
    let value = data.split_ascii_whitespace().find_map(|word| {
        word.strip_prefix(GATE_PREFIX)
            .or_else(|| word.strip_prefix("ox-gate="))
    })?;
    crate::relay::origin(value)
}

/// Older hosts publish `user-data=ox-gate=<origin>`. When iroh returns only
/// `ox-gate`, read the same host's TXT record before its value was truncated.
/// This also preserves operator-configured gates on hosts awaiting an update.
async fn legacy_gate(endpoint: &Endpoint, host: EndpointId) -> Option<String> {
    use iroh::dns::{N0_DNS_ENDPOINT_ORIGIN_PROD, N0_DNS_ENDPOINT_ORIGIN_STAGING};
    let domain = if iroh::endpoint::force_staging_infra() {
        N0_DNS_ENDPOINT_ORIGIN_STAGING
    } else {
        N0_DNS_ENDPOINT_ORIGIN_PROD
    };
    let name = format!("_iroh.{}.{domain}", host.to_z32());
    let mut records = endpoint
        .dns_resolver()
        .ok()?
        .lookup_txt(name, GATE_TIMEOUT)
        .await
        .ok()?;
    records.find_map(|record| gate_from_txt(&record.to_string()))
}

fn gate_from_txt(record: &str) -> Option<String> {
    gate_from_user_data(record.strip_prefix("user-data=")?)
}

/// The body of a self-admission at a relay gate: signed by this endpoint's
/// key over `ox-relay-gate/pairing/1\n<id>\n<issuedAt>`.
pub(crate) fn pairing_request(key: &iroh::SecretKey, issued_at: i64) -> serde_json::Value {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let id = key.public().to_string();
    let message = format!("ox-relay-gate/pairing/1\n{id}\n{issued_at}");
    let signature = B64.encode(key.sign(message.as_bytes()).to_bytes());
    serde_json::json!({"endpointId": id, "issuedAt": issued_at, "signature": signature})
}

/// When the host names a relay gate, ask it to admit this endpoint for a few
/// minutes, so it can reach a host whose relay admits only known keys. Done
/// during first pairing and when a paired host is slow to connect. Returns
/// whether the gate admitted it.
async fn admit_self(endpoint: &Endpoint, host: EndpointId, brand: Option<RelayBrand>) -> bool {
    use futures_util::StreamExt as _;
    let Ok(lookup) = endpoint.address_lookup() else {
        return false;
    };
    let mut found = Box::pin(lookup.resolve(host));
    let gate = tokio::time::timeout(GATE_TIMEOUT, async {
        while let Some(item) = found.next().await {
            if let Ok(Ok(item)) = item
                && let Some(data) = item.user_data()
            {
                if let Some(gate) = gate_from_user_data(data.as_ref()) {
                    return Some(gate);
                }
                if data.as_ref() == "ox-gate"
                    && let Some(gate) = legacy_gate(endpoint, host).await
                {
                    return Some(gate);
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let Some(gate) = gate else {
        return false;
    };
    // Admission is for our endpoint at this gate. Several remote hosts can
    // discover the same gate simultaneously when a laptop wakes.
    type Gate = std::sync::Arc<tokio::sync::Mutex<Admission>>;
    type AdmissionKey = (String, Option<RelayBrand>);
    static GATES: std::sync::LazyLock<Mutex<HashMap<AdmissionKey, Gate>>> =
        std::sync::LazyLock::new(Default::default);
    let brand = brand.filter(|_| gate == crate::relay::OX_GATE);
    let slot = GATES
        .lock()
        .unwrap()
        .entry((gate.clone(), brand))
        .or_default()
        .clone();
    let started = Instant::now();
    let mut admission = slot.lock().await;
    if let Some(retry_dial) = admission.cached(started) {
        return retry_dial;
    }
    let enrolled = match brand {
        Some(brand) => enroll(endpoint.secret_key(), brand).await,
        None => false,
    };
    let admitted = enrolled || request_admission(endpoint, &gate).await;
    admission.last = Some((Instant::now(), admitted));
    admitted
}

#[derive(Default)]
struct Admission {
    last: Option<(Instant, bool)>,
}

impl Admission {
    /// Callers already dialing when another host obtained admission should
    /// retry that dial. A later dial already started with admission in place.
    fn cached(&self, started: Instant) -> Option<bool> {
        let (finished, admitted) = self.last?;
        let lifetime = if admitted {
            SELF_ADMIT_EVERY
        } else {
            ADMISSION_RETRY
        };
        (started.saturating_duration_since(finished) < lifetime)
            .then_some(admitted && started <= finished)
    }
}

fn admission_http() -> Option<&'static reqwest::Client> {
    static ADMISSION_HTTP: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    ADMISSION_HTTP
        .get_or_init(|| {
            reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(GATE_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn enrollment_request(
    key: &iroh::SecretKey,
    brand: RelayBrand,
    issued_at: i64,
) -> serde_json::Value {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let id = key.public().to_string();
    let app = brand.name();
    let message = format!("ox-relay-gate/enroll/1\n{app}\n{id}\n{issued_at}");
    let signature = B64.encode(key.sign(message.as_bytes()).to_bytes());
    serde_json::json!({"app": app, "endpointId": id, "issuedAt": issued_at, "signature": signature})
}

pub(crate) async fn enroll(key: &iroh::SecretKey, brand: RelayBrand) -> bool {
    let Some(http) = admission_http() else {
        return false;
    };
    http.post(format!("{}/v1/enroll", crate::relay::OX_GATE))
        .json(&enrollment_request(key, brand, now_ms()))
        .send()
        .await
        .is_ok_and(|answer| answer.status().is_success())
}

async fn request_admission(endpoint: &Endpoint, gate: &str) -> bool {
    let Some(http) = admission_http() else {
        return false;
    };
    http.post(format!("{gate}/v1/pairing"))
        .json(&pairing_request(endpoint.secret_key(), now_ms()))
        .send()
        .await
        .is_ok_and(|answer| answer.status().is_success())
}

static LIVE: Mutex<Option<HashMap<EndpointId, Connection>>> = Mutex::new(None);
static WATCHERS: Mutex<Option<HashMap<usize, std::sync::Arc<tokio::sync::Notify>>>> =
    Mutex::new(None);

struct WatcherGuard(usize);
impl Drop for WatcherGuard {
    fn drop(&mut self) {
        if let Some(watchers) = WATCHERS.lock().unwrap().as_mut() {
            watchers.remove(&self.0);
        }
    }
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn live(id: EndpointId) -> Option<Connection> {
    LIVE.lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(&id).cloned())
        .filter(|c| c.close_reason().is_none())
}

/// How this process reaches a host right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    /// The relay that carries the traffic, or none on a direct path.
    pub relay: Option<String>,
    /// The round trip on that path.
    pub round_trip: Duration,
}
impl Reach {
    /// `direct, 23 ms` or `through OX relay in Helsinki, 80 ms`.
    pub fn label(&self) -> String {
        match self.relay_name() {
            None => format!("direct, {} ms", self.millis()),
            Some(relay) => format!("through {relay}, {} ms", self.millis()),
        }
    }

    /// `Direct · 23 ms` or `Relay · OX relay in Helsinki · 80 ms`, for a
    /// status line.
    pub fn short(&self) -> String {
        format!("{} · {} ms", self.path(), self.millis())
    }

    /// `Direct` or `Relay · OX relay in Helsinki`.
    pub fn path(&self) -> String {
        match self.relay_name() {
            None => "Direct".to_owned(),
            Some(relay) => format!("Relay · {relay}"),
        }
    }

    /// The round trip in whole milliseconds, at least 1.
    pub fn millis(&self) -> u128 {
        self.round_trip.as_millis().max(1)
    }

    /// The relay by the name Settings gives it: the OX relay, one of iroh's
    /// public relays, or the host name of any other.
    pub fn relay_name(&self) -> Option<String> {
        let relay = self.relay.as_deref()?;
        let ox = crate::relay::OX_RELAY.trim_start_matches("https://");
        Some(if relay == ox {
            crate::relay::Choice::Ox.label().to_owned()
        } else if relay.ends_with(".iroh.link") {
            "public relay".to_owned()
        } else {
            relay.to_owned()
        })
    }
}

/// The path the connection to this host uses, when there is a connection.
/// It is what is true at this moment: a connection starts on a relay and
/// moves to a direct path when the two networks allow one.
pub fn reach(origin: &str) -> Option<Reach> {
    let connection = live(id(origin).ok()?)?;
    let paths = connection.paths();
    let path = paths.iter().find(|path| path.is_selected())?;
    let relay = match path.remote_addr() {
        iroh::TransportAddr::Relay(url) => Some(
            url.host_str()
                .unwrap_or(url.as_str())
                .trim_end_matches('.')
                .to_owned(),
        ),
        _ => None,
    };
    Some(Reach {
        relay,
        round_trip: path.rtt(),
    })
}

/// Stop reusing this connection. A newer connection to the same host stays.
fn evict(id: EndpointId, connection: usize) {
    if let Some(live) = LIVE.lock().unwrap().as_mut()
        && live.get(&id).is_some_and(|c| c.stable_id() == connection)
    {
        live.remove(&id);
    }
}

/// Whether the host answers on this connection. Any reply is an answer: the
/// request is one no host serves, so it costs the host nothing.
async fn answers(connection: &Connection) -> bool {
    let ask = async {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        send.write_all(b"HEAD /api/ HTTP/1.1\r\nhost: ox\r\nconnection: close\r\n\r\n")
            .await
            .ok()?;
        // The sending side stays open until the reply: a host takes its
        // early end for a request the client gave up on.
        recv.read(&mut [0; 1]).await.ok()?
    };
    tokio::time::timeout(ANSWER, ask)
        .await
        .is_ok_and(|read| read.is_some())
}

/// Follow one connection until it ends. A connection whose path died still
/// looks open for up to 30 seconds, and every request on it waits out its own
/// timeout. So a connection that falls silent, or that may have lost its
/// network, is asked for an answer; without one it is closed, which ends its
/// streams at once and lets their owners connect again.
///
/// A connection requests no longer use is kept open only by the streams
/// still on it: the watcher then holds it just while it looks, so it closes
/// with its last stream.
async fn watch(
    id: EndpointId,
    connection: Connection,
    local_check: std::sync::Arc<tokio::sync::Notify>,
) {
    let heard = |c: &Connection| c.stats().udp_rx.datagrams;
    let weak = connection.weak_handle();
    let stable = connection.stable_id();
    let _guard = WatcherGuard(stable);
    let closed = weak.closed();
    tokio::pin!(closed);
    let mut packets = heard(&connection);
    let mut since = Instant::now();
    let mut kept = Some(connection);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // `notify_waiters` reaches only a `Notified` that exists when it is
    // called. One is always waiting, also while a check is under way: the
    // answer to that check may have come over the path that just changed,
    // so a change reported during it asks again.
    let check = CHECK.notified();
    tokio::pin!(check);
    let local = local_check.notified();
    tokio::pin!(local);
    loop {
        if kept.is_some() && !live(id).is_some_and(|c| c.stable_id() == stable) {
            kept = None;
        }
        let asked = tokio::select! {
            _ = &mut closed => break,
            _ = check.as_mut() => {
                check.set(CHECK.notified());
                true
            }
            _ = local.as_mut() => {
                local.set(local_check.notified());
                true
            }
            _ = tick.tick() => false,
        };
        if kept.is_some() && !live(id).is_some_and(|c| c.stable_id() == stable) {
            kept = None;
        }
        let Some(connection) = kept.clone().or_else(|| weak.upgrade()) else {
            break;
        };
        if !asked {
            let now = heard(&connection);
            if now != packets {
                packets = now;
                since = Instant::now();
                continue;
            }
            if since.elapsed() < SILENT {
                continue;
            }
        }
        if !answers(&connection).await {
            connection.close(0u32.into(), b"unresponsive");
            break;
        }
        packets = heard(&connection);
        since = Instant::now();
    }
    evict(id, stable);
}

/// One dial per host at a time: callers that arrive while a host is being
/// dialed share the connection it makes.
fn dialing(id: EndpointId) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static DIALING: Mutex<Option<HashMap<EndpointId, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
        Mutex::new(None);
    DIALING
        .lock()
        .unwrap()
        .get_or_insert_default()
        .entry(id)
        .or_default()
        .clone()
}

fn unreachable(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        format!("Could not reach the OX host: {error}"),
    )
}

/// Dial, and ask the relay gate for admission beside it. When admission
/// comes through while the first dial is still going, a second dial starts
/// next to it and whichever connects first is used: the first may be about to
/// succeed on a direct path or a relay that already admits this key, and
/// starting over would throw that away. A dial that fails is retried once
/// admission has been asked for, if it was given.
async fn race_admission<C, Fut>(
    dial: impl Fn() -> Fut,
    admission: impl Future<Output = bool>,
) -> io::Result<C>
where
    Fut: Future<Output = io::Result<C>>,
{
    let first = dial();
    tokio::pin!(admission, first);
    tokio::select! {
        biased;
        dialed = &mut first => match dialed {
            Ok(connection) => Ok(connection),
            Err(e) => {
                if !admission.await {
                    return Err(e);
                }
                dial().await
            }
        },
        admitted = &mut admission => {
            if !admitted {
                return first.await;
            }
            let second = dial();
            tokio::pin!(second);
            tokio::select! {
                biased;
                dialed = &mut first => match dialed {
                    Ok(connection) => Ok(connection),
                    Err(_) => second.await,
                },
                dialed = &mut second => match dialed {
                    Ok(connection) => Ok(connection),
                    Err(_) => first.await,
                },
            }
        }
    }
}

async fn connect(
    id: EndpointId,
    first_contact: bool,
    brand: Option<RelayBrand>,
) -> io::Result<Connection> {
    let endpoint = endpoint().await?;
    // Driven on the client runtime: when the caller gives up first, a
    // connection made after a self-admission is still kept for its next try.
    on_runtime(async move {
        let dial = || async {
            tokio::time::timeout(CONNECT, endpoint.connect(address(id), ALPN))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "The OX host did not answer.")
                })?
                .map_err(unreachable)
        };
        let turn = dialing(id);
        let _turn = turn.lock().await;
        if let Some(connection) = live(id) {
            return Ok(connection);
        }
        let admission = async {
            if !first_contact {
                tokio::time::sleep(ADMISSION_DELAY).await;
            }
            // Once started, finish the admission even if a direct path wins.
            tokio::spawn(admit_self(endpoint, id, brand))
                .await
                .unwrap_or(false)
        };
        let connection = race_admission(dial, admission).await?;
        let local_check = std::sync::Arc::new(tokio::sync::Notify::new());
        WATCHERS
            .lock()
            .unwrap()
            .get_or_insert_default()
            .insert(connection.stable_id(), local_check.clone());
        LIVE.lock()
            .unwrap()
            .get_or_insert_default()
            .insert(id, connection.clone());
        tokio::spawn(watch(id, connection.clone(), local_check));
        // Once now, for the relay it answered on, and once when a direct
        // path has had time to open.
        tokio::spawn(async move {
            remember(endpoint, id).await;
            tokio::time::sleep(DIRECT_PATH).await;
            remember(endpoint, id).await;
        });
        Ok(connection)
    })
    .await
}

/// Stop reusing the connection a request failed or timed out on. It may have
/// been on a path that died with a network change, which the connection
/// itself only notices later: the next request dials again, and the
/// connection is asked for an answer so its other streams do not wait.
/// `connection` is [`Stream::connection`]; a newer connection is kept.
pub(crate) fn forget(origin: &str, connection: usize) {
    if connection == 0 {
        return;
    }
    if let Ok(id) = id(origin) {
        evict(id, connection);
        let watcher = WATCHERS
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|map| map.get(&connection).cloned());
        if let Some(watcher) = watcher {
            watcher.notify_one();
        }
    }
}

/// Open one stream to the host, reusing the live connection when there is one.
pub(crate) async fn open(origin: &str) -> io::Result<Stream> {
    open_for(origin, false, None).await
}

/// Tests: make every request to this host pay `delay` once, as a round trip
/// on a slow path would. Each request opens its own stream, so the time a
/// sequence of requests takes counts the round trips it waited for.
#[cfg(test)]
pub(crate) fn delay_streams(origin: &str, delay: Duration) {
    DELAYS
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(origin.to_owned(), delay);
}
#[cfg(test)]
static DELAYS: Mutex<Option<HashMap<String, Duration>>> = Mutex::new(None);
#[cfg(test)]
fn test_delay(origin: &str) -> Option<Duration> {
    DELAYS.lock().unwrap().as_ref()?.get(origin).copied()
}

/// `first_contact` is a pairing: this device is new to the host and its relay.
async fn open_for(
    origin: &str,
    first_contact: bool,
    brand: Option<RelayBrand>,
) -> io::Result<Stream> {
    #[cfg(test)]
    if let Some(delay) = test_delay(origin) {
        tokio::time::sleep(delay).await;
    }
    let id = id(origin)?;
    if let Some(connection) = live(id) {
        match connection.open_bi().await {
            Ok((send, recv)) => return Ok(Stream::on(&connection, send, recv)),
            Err(_) => evict(id, connection.stable_id()),
        }
    }
    let connection = connect(id, first_contact, brand).await?;
    let (send, recv) = connection.open_bi().await.map_err(unreachable)?;
    Ok(Stream::on(&connection, send, recv))
}

/// Both directions of one QUIC stream as a single byte stream.
pub(crate) struct Stream {
    send: SendStream,
    recv: RecvStream,
    connection: usize,
}
impl Stream {
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(crate) fn new(send: SendStream, recv: RecvStream) -> Self {
        Self {
            send,
            recv,
            connection: 0,
        }
    }
    fn on(connection: &Connection, send: SendStream, recv: RecvStream) -> Self {
        Self {
            send,
            recv,
            connection: connection.stable_id(),
        }
    }
    /// Which connection carries this stream, for [`forget`].
    pub(crate) fn connection(&self) -> usize {
        self.connection
    }
}
impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

pub(crate) struct Answer {
    pub status: hyper::StatusCode,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

/// One `POST /api/{path}` with a JSON body over a stream of its own.
pub(crate) async fn post(
    origin: &str,
    path: &str,
    cookie: Option<&hyper::header::HeaderValue>,
    body: Vec<u8>,
    timeout: Duration,
    identity: Option<&crate::devices::ClientIdentity>,
    extra: &[(&'static str, &'static str)],
) -> io::Result<Answer> {
    // Asking to pair: by invitation, or in a host's pairing window.
    let first_contact = matches!(path, "pair" | "pair/window");
    let brand = RelayBrand::from_address(origin).filter(|_| first_contact);
    let canonical;
    let origin = if brand.is_some() {
        canonical = self::origin(origin).ok_or_else(|| io::Error::other("Invalid OX host key"))?;
        canonical.as_str()
    } else {
        origin
    };
    let used = std::sync::atomic::AtomicUsize::new(0);
    let exchange = async {
        let stream = open_for(origin, first_contact, brand).await?;
        used.store(stream.connection(), std::sync::atomic::Ordering::Relaxed);
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .map_err(unreachable)?;
        let _driver = AbortOnDrop(tokio::spawn(connection));
        let mut request = hyper::Request::post(format!("/api/{path}"))
            .header(hyper::header::HOST, &origin[SCHEME.len()..])
            .header(hyper::header::ORIGIN, origin)
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .header(hyper::header::CONNECTION, "close");
        if let Some(cookie) = cookie {
            request = request.header(hyper::header::COOKIE, cookie);
        }
        if let Some(identity) = identity {
            if let Some(platform) = &identity.platform {
                request = request.header(crate::devices::PLATFORM_HEADER, platform.as_str());
            }
            if let Some(version) = &identity.app_version {
                request = request.header(crate::devices::VERSION_HEADER, version.as_str());
            }
        }
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let request = request
            .body(Full::new(Bytes::from(body)))
            .map_err(io::Error::other)?;
        let response = sender.send_request(request).await.map_err(unreachable)?;
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, REPLY_LIMIT)
            .collect()
            .await
            .map_err(|_| io::Error::other("The OX host sent an unreadable reply."))?
            .to_bytes();
        Ok(Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    };
    let answer = tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "The OX host did not answer."))
        .and_then(|answer| answer);
    if answer.is_err() {
        forget(origin, used.into_inner());
    }
    answer
}

/// Whether the host answers the question a connection's watcher asks it.
#[cfg(test)]
pub(crate) async fn host_answers(origin: &str) -> bool {
    answers(&live(id(origin).unwrap()).unwrap()).await
}

/// This process's endpoint id, for tests that check what a host recorded.
#[cfg(test)]
pub(crate) async fn local_id() -> EndpointId {
    endpoint().await.unwrap().id()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };

    /// A host that answers every stream with one line, after `delay`
    /// milliseconds, or, once muted, takes streams and says nothing: what a
    /// host behind a dead path looks like.
    struct Host {
        origin: String,
        id: EndpointId,
        muted: Arc<AtomicBool>,
        delay: Arc<AtomicU64>,
        streams: Arc<AtomicUsize>,
        connections: Arc<AtomicUsize>,
        _endpoint: Endpoint,
    }

    async fn host() -> Host {
        let (host, addr) = unknown_host().await;
        know(addr);
        host
    }

    /// A host and where it listens, which nothing has been told yet.
    async fn unknown_host() -> (Host, EndpointAddr) {
        let endpoint = builder().alpns(vec![ALPN.to_vec()]).bind().await.unwrap();
        let mut addr = EndpointAddr::new(endpoint.id());
        for mut socket in endpoint.bound_sockets() {
            if socket.ip().is_unspecified() {
                socket.set_ip(match socket {
                    std::net::SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                    std::net::SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
                });
            }
            addr = addr.with_ip_addr(socket);
        }
        let muted = Arc::new(AtomicBool::new(false));
        let delay = Arc::new(AtomicU64::new(0));
        let streams = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        let (accepting, mute, wait, taken, count) = (
            endpoint.clone(),
            muted.clone(),
            delay.clone(),
            streams.clone(),
            connections.clone(),
        );
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                let (mute, wait, taken, count) =
                    (mute.clone(), wait.clone(), taken.clone(), count.clone());
                tokio::spawn(async move {
                    let Ok(connection) = incoming.await else {
                        return;
                    };
                    count.fetch_add(1, Ordering::Relaxed);
                    let mut held = Vec::new();
                    while let Ok((mut send, recv)) = connection.accept_bi().await {
                        taken.fetch_add(1, Ordering::Relaxed);
                        if mute.load(Ordering::Relaxed) {
                            held.push((send, recv));
                            continue;
                        }
                        let wait = Duration::from_millis(wait.load(Ordering::Relaxed));
                        tokio::spawn(async move {
                            tokio::time::sleep(wait).await;
                            let _ = send.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await;
                            let _ = send.finish();
                            drop(recv);
                        });
                    }
                });
            }
        });
        let host = Host {
            origin: origin_of(endpoint.id()),
            id: endpoint.id(),
            muted,
            delay,
            streams,
            connections,
            _endpoint: endpoint,
        };
        (host, addr)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_is_dialed_where_it_was_last_reached_and_that_is_remembered() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh-addresses.json");
        let (host, addr) = unknown_host().await;
        let at: Vec<String> = addr.ip_addrs().map(|socket| socket.to_string()).collect();
        // Nothing but the saved file says where this host is: tests have no
        // address lookup service.
        save_addresses(&path, host.id, at.clone()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        load_addresses(&path, remembered());
        open(&host.origin).await.unwrap();

        // A connection records where it reached its host.
        let (other, addr) = unknown_host().await;
        know(addr.clone());
        assert_eq!(reach(&other.origin), None);
        open(&other.origin).await.unwrap();
        // Tests have no relay, so the path is a direct one.
        let reached = reach(&other.origin).unwrap();
        assert_eq!(reached.relay, None);
        assert!(
            reached.label().starts_with("direct, "),
            "{}",
            reached.label()
        );
        assert_eq!(
            Reach {
                relay: Some("relay.example".into()),
                round_trip: Duration::from_millis(80)
            }
            .label(),
            "through relay.example, 80 ms"
        );
        let found = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(info) = remembered().get_endpoint_info(other.id) {
                    break info;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the address in use is remembered");
        assert!(
            found
                .ip_addrs()
                .any(|socket| addr.ip_addrs().any(|a| a == socket))
        );
    }

    #[test]
    fn a_path_is_named_as_settings_names_its_relay() {
        let reach = |relay: Option<&str>, ms| Reach {
            relay: relay.map(str::to_owned),
            round_trip: Duration::from_millis(ms),
        };
        assert_eq!(reach(None, 0).short(), "Direct · 1 ms");
        assert_eq!(
            reach(Some("relay-hel1.oxstack.eu"), 38).short(),
            "Relay · OX relay in Helsinki · 38 ms"
        );
        assert_eq!(
            reach(Some("euc1-1.relay.n0.iroh-canary.iroh.link"), 41).label(),
            "through public relay, 41 ms"
        );
        assert_eq!(
            reach(Some("relay.example.org"), 12).path(),
            "Relay · relay.example.org"
        );
    }

    #[test]
    fn the_address_file_keeps_the_hosts_seen_last_and_survives_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh-addresses.json");
        std::fs::write(&path, b"not json").unwrap();
        assert!(read_addresses(&path).hosts.is_empty());
        let key = |n: u8| iroh::SecretKey::from_bytes(&[n; 32]).public();
        for n in 0..=REMEMBERED_HOSTS as u8 {
            let mut saved = read_addresses(&path);
            // Each host was seen a second after the one before.
            for reached in saved.hosts.values_mut() {
                reached.seen -= 1;
            }
            std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
            save_addresses(&path, key(n), vec!["127.0.0.1:1".into()]).unwrap();
        }
        let saved = read_addresses(&path);
        assert_eq!(saved.hosts.len(), REMEMBERED_HOSTS);
        assert!(!saved.hosts.contains_key(&key(0).to_string()));
        assert!(
            saved
                .hosts
                .contains_key(&key(REMEMBERED_HOSTS as u8).to_string())
        );

        // An address that is neither a socket nor a relay URL is dropped.
        let lookup = iroh::address_lookup::MemoryLookup::new();
        save_addresses(
            &path,
            key(200),
            vec![
                "192.0.2.7:4433".into(),
                "https://relay.example./".into(),
                "nonsense".into(),
            ],
        )
        .unwrap();
        load_addresses(&path, &lookup);
        let info = lookup.get_endpoint_info(key(200)).unwrap();
        assert_eq!(info.ip_addrs().count(), 1);
        assert_eq!(info.relay_urls().count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_whose_host_stopped_answering_is_closed_and_replaced() {
        let host = host().await;
        let first = open(&host.origin).await.unwrap().connection();
        let connection = live(host.id).unwrap();
        // A host that answers keeps its connection through a check.
        network_changed();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(live(host.id).unwrap().stable_id(), first);

        host.muted.store(true, Ordering::Relaxed);
        let asked = Instant::now();
        network_changed();
        // Closing it ends every stream it carries, which is what tells a
        // session to connect again.
        tokio::time::timeout(ANSWER + Duration::from_secs(2), connection.closed())
            .await
            .expect("a connection without an answer is closed");
        assert!(asked.elapsed() >= ANSWER);
        tokio::time::timeout(Duration::from_secs(2), async {
            while live(host.id).is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a closed connection is not reused");

        host.muted.store(false, Ordering::Relaxed);
        assert_ne!(open(&host.origin).await.unwrap().connection(), first);
    }

    /// A network change reported while a check is waiting for its answer is
    /// checked again afterwards: that answer may have come over the path the
    /// change took away. Here the host answers the first check late and
    /// stops answering in between, so only a second check finds it gone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_network_change_during_a_check_is_checked_again() {
        let host = host().await;
        let streams = host.streams.clone();
        let taken = |n: usize| {
            let streams = streams.clone();
            tokio::time::timeout(Duration::from_secs(3), async move {
                while streams.load(Ordering::Relaxed) < n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
        };
        open(&host.origin).await.unwrap();
        let connection = live(host.id).unwrap();
        // The stream `open` made ends when it is dropped, and the host takes it.
        taken(1).await.expect("the opened stream reaches the host");
        let late = Duration::from_secs(1);
        host.delay.store(late.as_millis() as u64, Ordering::Relaxed);
        network_changed();
        // The first check has reached the host and waits for its answer.
        taken(2).await.expect("the host is asked");
        host.muted.store(true, Ordering::Relaxed);
        let asked = Instant::now();
        network_changed();
        tokio::time::timeout(late + ANSWER + Duration::from_secs(2), connection.closed())
            .await
            .expect("the change during the check is checked");
        assert!(asked.elapsed() >= ANSWER);
    }

    /// A dial that admission at the relay gate overtook is not thrown away:
    /// it races the dial made after admission, and whichever connects first
    /// is used. Dials are real; a dead path is a socket that never answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dial_overtaken_by_admission_still_wins_when_it_connects_first() {
        let host = host().await;
        let reachable = address(host.id);
        let dead = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let unanswered = EndpointAddr::new(iroh::SecretKey::from_bytes(&[7; 32]).public())
            .with_ip_addr(dead.local_addr().unwrap());
        let endpoint = builder().bind().await.unwrap();
        const ADMITTED: Duration = Duration::from_millis(200);
        const SLOW: Duration = Duration::from_millis(1500);
        // Each dial is (how long before it starts, where it goes).
        let race = |plan: [(Duration, EndpointAddr); 2]| {
            let dials = AtomicUsize::new(0);
            let endpoint = &endpoint;
            let admission = async {
                tokio::time::sleep(ADMITTED).await;
                true
            };
            async move {
                let started = Instant::now();
                let dial = || {
                    let (wait, to) = plan[dials.fetch_add(1, Ordering::Relaxed)].clone();
                    async move {
                        tokio::time::sleep(wait).await;
                        tokio::time::timeout(Duration::from_secs(8), endpoint.connect(to, ALPN))
                            .await
                            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
                            .map_err(unreachable)
                    }
                };
                let connection = race_admission(dial, admission).await;
                (connection, started.elapsed(), dials.load(Ordering::Relaxed))
            }
        };

        // The first dial is slow but gets through; the one after admission
        // would hang. Before, the first was dropped once admission came
        // through, and the connection waited for the second to time out.
        let (connection, took, dials) = race([
            (SLOW, reachable.clone()),
            (Duration::ZERO, unanswered.clone()),
        ])
        .await;
        assert_eq!(connection.unwrap().remote_id(), host.id);
        assert_eq!(dials, 2);
        assert!(
            took >= SLOW && took < SLOW + Duration::from_secs(2),
            "{took:?}"
        );

        // The first dial hangs; the one after admission gets through.
        let (connection, took, _) =
            race([(Duration::ZERO, unanswered), (Duration::ZERO, reachable)]).await;
        assert_eq!(connection.unwrap().remote_id(), host.id);
        assert!(took >= ADMITTED && took < SLOW, "{took:?}");
        drop(dead);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn requests_that_arrive_together_share_one_dial() {
        let host = host().await;
        let opened = futures_util::future::join_all((0..8).map(|_| open(&host.origin))).await;
        let used: std::collections::HashSet<_> = opened
            .iter()
            .map(|stream| stream.as_ref().unwrap().connection())
            .collect();
        assert_eq!(used.len(), 1);
        // The host counts a connection once its side of the handshake ends.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(host.connections.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_failure_on_an_old_connection_keeps_the_new_one() {
        let host = host().await;
        let current = open(&host.origin).await.unwrap().connection();
        forget(&host.origin, current.wrapping_add(1));
        assert_eq!(live(host.id).unwrap().stable_id(), current);
        let stream = open(&host.origin).await.unwrap();
        let retired = live(host.id).unwrap().weak_handle();
        forget(&host.origin, current);
        assert!(live(host.id).is_none());
        // The host still answers, so the stream on the retired connection
        // goes on, and the connection closes when that stream is gone. A
        // client whose requests keep failing does not collect connections.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(
            retired
                .upgrade()
                .is_some_and(|c| c.close_reason().is_none())
        );
        let closed = retired.closed();
        drop(stream);
        tokio::time::timeout(Duration::from_secs(3), closed)
            .await
            .expect("a retired connection closes with its last stream");
        assert!(retired.upgrade().is_none_or(|c| c.close_reason().is_some()));
    }

    #[test]
    fn an_endpoint_key_is_saved_privately_and_reused() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iroh-endpoint-key.json");
        let first = load_or_create_key(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(load_or_create_key(&path).unwrap(), first);
        let other = load_or_create_key(&dir.path().join("other.json")).unwrap();
        assert_ne!(other, first);
        // The same key gives the same endpoint id on every start.
        assert_eq!(
            iroh::SecretKey::from_bytes(&first).public(),
            iroh::SecretKey::from_bytes(&load_or_create_key(&path).unwrap()).public()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(load_or_create_key(&path).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&path, b"{\"key\":\"short\"}").unwrap();
        assert!(load_or_create_key(&path).is_err());
    }

    #[test]
    fn admission_retries_transient_errors_and_shares_success_with_waiting_dials() {
        let finished = Instant::now() + Duration::from_secs(1);
        let mut admission = Admission {
            last: Some((finished, false)),
        };
        assert_eq!(admission.cached(finished), Some(false));
        assert_eq!(admission.cached(finished + ADMISSION_RETRY), None);
        admission.last = Some((finished, true));
        assert_eq!(
            admission.cached(finished - Duration::from_millis(1)),
            Some(true)
        );
        assert_eq!(admission.cached(finished + ADMISSION_RETRY), Some(false));
        assert_eq!(admission.cached(finished + SELF_ADMIT_EVERY), None);
    }

    #[test]
    fn recover_an_older_hosts_gate_from_its_original_txt_record() {
        let key = iroh::SecretKey::from_bytes(&[2; 32]);
        let records = [
            "relay=https://relay.example/",
            "user-data=ox-gate=https://gate.example:8443",
        ];
        let name = format!("_iroh.{}.dns.iroh.link.", key.public().to_z32());
        let decoded =
            iroh::endpoint_info::EndpointInfo::from_txt_lookup(name, records.iter()).unwrap();
        let data = decoded.user_data().unwrap().as_ref();
        let gate = if data == "ox-gate" {
            records.iter().find_map(|record| gate_from_txt(record))
        } else {
            gate_from_user_data(data)
        };
        assert_eq!(gate.as_deref(), Some("https://gate.example:8443"));
        assert!(gate_from_txt("relay=ox-gate=https://unrelated.example").is_none());
        assert!(gate_from_txt("user-data=ox-gate=https://gate.example/private").is_none());
    }

    #[test]
    fn a_host_names_its_gate_in_its_address_record() {
        for (data, gate) in [
            (
                "ox-gate=https://gate.oxstack.eu",
                Some("https://gate.oxstack.eu"),
            ),
            (
                "other=1 ox-gate=https://gate.example:8443/",
                Some("https://gate.example:8443"),
            ),
            ("ox-gate=http://gate.example", None),
            ("ox-gate=https://192.0.2.1", None),
            ("ox-gate=https://gate.example/v1", None),
            ("ox-gate=https://user@gate.example", None),
            ("gate=https://gate.example", None),
            ("", None),
        ] {
            assert_eq!(gate_from_user_data(data).as_deref(), gate, "{data}");
        }
    }

    #[test]
    fn a_self_admission_is_signed_by_the_endpoint_key_as_the_gate_reads_it() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        let key = iroh::SecretKey::from_bytes(&[9; 32]);
        let body = pairing_request(&key, 1_800_000_000_000);
        let id = key.public().to_string();
        assert_eq!(body["endpointId"], id.as_str());
        assert_eq!(body["issuedAt"], 1_800_000_000_000_i64);
        assert_eq!(
            body.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["endpointId", "issuedAt", "signature"]
        );
        let signature: [u8; 64] = B64
            .decode(body["signature"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let message = format!("ox-relay-gate/pairing/1\n{id}\n1800000000000");
        key.public()
            .verify(message.as_bytes(), &iroh::Signature::from_bytes(&signature))
            .unwrap();
    }

    #[test]
    fn a_branded_enrollment_signs_the_app_and_endpoint_key() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};

        let key = iroh::SecretKey::from_bytes(&[9; 32]);
        let timestamp = 1_800_000_000_000;
        for brand in [RelayBrand::Ox, RelayBrand::Oxe] {
            let body = enrollment_request(&key, brand, timestamp);
            let id = key.public().to_string();
            let app = brand.name();
            assert_eq!(body["endpointId"], id.as_str());
            assert_eq!(body["issuedAt"], timestamp);
            assert_eq!(body["app"], app);
            let signature: [u8; 64] = B64
                .decode(body["signature"].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap();
            let text = format!("ox-relay-gate/enroll/1\n{app}\n{id}\n{timestamp}");
            key.public()
                .verify(text.as_bytes(), &iroh::Signature::from_bytes(&signature))
                .unwrap();
        }
    }

    #[test]
    fn only_a_canonical_host_key_is_an_origin() {
        let key = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let canonical = origin_of(key);
        assert_eq!(origin(&canonical).as_deref(), Some(canonical.as_str()));
        assert_eq!(
            origin(&format!("{canonical}/")).as_deref(),
            Some(canonical.as_str())
        );
        assert_eq!(short_name(&canonical).map(str::len), Some(8));
        for refused in [
            canonical.to_uppercase(),
            format!("{canonical}/path"),
            format!("{canonical}#pair=x"),
            canonical.replace("iroh://", "https://"),
            canonical[..canonical.len() - 1].to_owned(),
            "iroh://".to_owned(),
        ] {
            assert!(origin(&refused).is_none(), "{refused}");
        }
    }
}
