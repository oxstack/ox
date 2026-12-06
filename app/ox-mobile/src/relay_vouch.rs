//! Vouching at the OX relay gate with Apple App Attest.
//!
//! The OX relay admits only endpoint ids its gate knows. On iOS the phone
//! proves with App Attest that it is the signed OX app: it registers an App
//! Attest key at the gate once, then vouches with an assertion by that key for
//! its own endpoint id and the endpoint id of every paired host, which admits
//! them for 30 days. The relay gate's README describes the routes and the
//! exact client data hashes.
//!
//! The phone vouches after its credentials load at start, again when a day
//! has passed while the app is in use, and right after it pairs with a new
//! host. Everything runs on a thread of its own: a failure is logged and
//! retried later with a growing delay, and never reaches the interface.
//!
//! It always vouches at the OX gate, for every paired host, without reading
//! the gate each host names in its address record. Only the OX gate accepts
//! this app's App Attest key: another gate would have to list OX's Apple app
//! id itself. Reading every host's address record needs the iroh address
//! lookup per host before each vouch, and a host's choice can change after
//! the vouch. An id admitted at a relay its host does not use costs nothing,
//! and the admission is ready when the host switches to the OX relay.
//!
//! Android has no App Attest; Play Integrity comes later. Nothing here is
//! built for Android.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{io, path::Path};

#[cfg(target_os = "ios")]
mod ios;
#[cfg(test)]
mod tests;

/// The gate's limit on ids in one vouch.
pub(crate) const MAX_IDS: usize = 8;
/// Vouch again after this long, well inside the gate's 30-day admission.
pub(crate) const VOUCH_EVERY: u64 = 24 * 60 * 60;
/// The first retry after a failure; each further failure doubles it.
const FIRST_RETRY: u64 = 5 * 60;
const LONGEST_RETRY: u64 = 6 * 60 * 60;
/// After the gate refuses an attestation, try a new key only this much later.
pub(crate) const REJECTED_RETRY: u64 = 7 * 24 * 60 * 60;
/// Where the key id and the last vouch are kept, in the app's private storage.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) const STATE_FILE: &str = "relay-vouch.json";
const VOUCH_CONTEXT: &str = "ox-relay-gate/vouch/1";

/// The endpoint id of a host paired by its key: the 64 hex characters of
/// `iroh://<key>`. A legacy or malformed address has none.
pub(crate) fn endpoint_id(origin: &str) -> Option<String> {
    ox_host_web::client::canonical_origin(origin)?
        .strip_prefix(ox_host_web::iroh_link::SCHEME)
        .map(str::to_owned)
}

/// The endpoint id of a secret endpoint key, as the gate reads it.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn own_endpoint_id(key: &[u8; 32]) -> String {
    iroh::SecretKey::from_bytes(key).public().to_string()
}

fn is_endpoint_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The ids to vouch for: this phone's own and each paired host's, each once,
/// in a stable order. With no paired host there is nothing to vouch for.
pub(crate) fn vouch_ids<'a>(own: &str, origins: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut ids: Vec<String> = origins.into_iter().filter_map(endpoint_id).collect();
    if ids.is_empty() {
        return ids;
    }
    ids.push(own.to_owned());
    ids.retain(|id| is_endpoint_id(id));
    ids.sort();
    ids.dedup();
    ids
}

/// The ids split into vouches of at most [`MAX_IDS`].
pub(crate) fn chunks(ids: &[String]) -> impl Iterator<Item = &[String]> {
    ids.chunks(MAX_IDS)
}

/// The `clientDataHash` for `attestKey`: SHA-256 of the 32 challenge bytes.
pub(crate) fn register_hash(challenge: &str) -> Option<[u8; 32]> {
    let bytes = URL_SAFE_NO_PAD
        .decode(challenge.trim_end_matches('='))
        .ok()?;
    (bytes.len() == 32).then(|| Sha256::digest(&bytes).into())
}

/// The `clientDataHash` for `generateAssertion`: SHA-256 of
/// `ox-relay-gate/vouch/1\n<challenge>\n<ids joined with ",">`.
pub(crate) fn vouch_hash(challenge: &str, ids: &[String]) -> [u8; 32] {
    let message = format!("{VOUCH_CONTEXT}\n{challenge}\n{}", ids.join(","));
    Sha256::digest(message.as_bytes()).into()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Register<'a> {
    pub platform: &'static str,
    pub key_id: &'a str,
    pub attestation: String,
    pub challenge: &'a str,
}

impl<'a> Register<'a> {
    pub(crate) fn new(key_id: &'a str, attestation: &[u8], challenge: &'a str) -> Self {
        Self {
            platform: "ios",
            key_id,
            attestation: STANDARD.encode(attestation),
            challenge,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Vouch<'a> {
    pub platform: &'static str,
    pub key_id: &'a str,
    pub assertion: String,
    pub challenge: &'a str,
    pub endpoint_ids: &'a [String],
}

impl<'a> Vouch<'a> {
    pub(crate) fn new(
        key_id: &'a str,
        assertion: &[u8],
        challenge: &'a str,
        endpoint_ids: &'a [String],
    ) -> Self {
        Self {
            platform: "ios",
            key_id,
            assertion: STANDARD.encode(assertion),
            challenge,
            endpoint_ids,
        }
    }
}

#[derive(Deserialize)]
struct Challenge {
    challenge: String,
}

/// Every answer but a challenge: `{"status": <word>, "reason"?: <word>}`.
#[derive(Deserialize, Debug, Default)]
pub(crate) struct Answer {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
}

/// What the phone does with a gate answer that was not a success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The gate does not know the key, or no longer accepts its assertions:
    /// register a new one.
    NewKey,
    /// The gate refused the attestation: wait [`REJECTED_RETRY`].
    Rejected,
    /// Anything else: try again later.
    Later,
}

pub(crate) fn refusal(status: u16, answer: &Answer) -> Refusal {
    match (status, answer.status.as_str()) {
        (409, "unknown_key") => Refusal::NewKey,
        (403, "assertion_rejected") if answer.reason.as_deref() != Some("counter") => {
            Refusal::NewKey
        }
        (403, "attestation_rejected") => Refusal::Rejected,
        _ => Refusal::Later,
    }
}

/// A failed App Attest call, from its `DCError` code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttestError {
    /// `featureUnsupported`.
    Unsupported,
    /// `invalidKey`: the key is gone, for example after a restore.
    InvalidKey,
    /// `serverUnavailable`: try again later with the same key.
    ServerUnavailable,
    Other,
}

impl AttestError {
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Unsupported,
            3 => Self::InvalidKey,
            4 => Self::ServerUnavailable,
            _ => Self::Other,
        }
    }
}

/// Apple's `DCAppAttestService`, or a stand-in in tests.
pub(crate) trait AppAttest {
    fn supported(&self) -> bool;
    fn generate_key(&self) -> Result<String, AttestError>;
    fn attest_key(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError>;
    fn assertion(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError>;
}

/// A `POST` to the gate: the status and the JSON answer, or why it was not
/// sent or not answered.
pub(crate) trait Gate {
    fn post(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), String>;
}

/// What the phone keeps between runs.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct State {
    /// The App Attest key id, as Apple's base64.
    pub key_id: Option<String>,
    /// Whether the gate registered `key_id`.
    pub registered: bool,
    /// The ids admitted by the last complete vouch, and when (Unix seconds).
    pub vouched: Vec<String>,
    pub vouched_at: u64,
    /// Failures since the last success, and when to try again.
    pub failures: u32,
    pub retry_at: u64,
    /// The gate refused this app's attestation; see [`REJECTED_RETRY`].
    pub rejected: bool,
}

impl State {
    /// Whether `ids` need a vouch now: one is new, or a day has passed (or the
    /// clock went back by more than a day).
    pub(crate) fn due(&self, ids: &[String], now: u64) -> bool {
        ids.iter().any(|id| !self.vouched.contains(id))
            || now.saturating_sub(self.vouched_at) >= VOUCH_EVERY
            || self.vouched_at > now.saturating_add(VOUCH_EVERY)
    }

    fn failed(&mut self, now: u64, delay: u64) {
        self.failures = self.failures.saturating_add(1);
        self.retry_at = now.saturating_add(delay);
    }

    fn forget_key(&mut self) {
        self.key_id = None;
        self.registered = false;
    }
}

/// How long the driver may sleep before its next run: until a pending retry
/// falls due, or `check_every` seconds when none is sooner, and at least a
/// second so a retry that is due now does not spin.
pub(crate) fn sleep_for(state: &State, now: u64, check_every: u64) -> u64 {
    let retry = (state.failures > 0 && state.retry_at > now).then(|| state.retry_at - now);
    retry
        .map_or(check_every, |retry| retry.min(check_every))
        .max(1)
}

/// The delay before the next try after `failures` failures in a row.
pub(crate) fn backoff(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(16);
    FIRST_RETRY
        .saturating_mul(1 << doublings)
        .min(LONGEST_RETRY)
}

/// How one run ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The gate admitted every id.
    Vouched,
    /// No paired host, or nothing due yet.
    Idle,
    /// This device has no App Attest.
    Unsupported,
    /// The run failed; the state says when to try again.
    Failed(String),
}

enum Failure {
    Unsupported,
    Rejected,
    NewKey,
    Later(String),
}

/// One run: register a key when there is none, then vouch for `ids` when they
/// are due. `paired` is set right after a new pairing, which tries once even
/// while a retry is pending, unless the gate refused the attestation.
pub(crate) fn run(
    state: &mut State,
    ids: &[String],
    now: u64,
    paired: bool,
    attest: &impl AppAttest,
    gate: &impl Gate,
) -> Outcome {
    if ids.is_empty() || !state.due(ids, now) {
        return Outcome::Idle;
    }
    let waiting = now < state.retry_at && state.retry_at <= now.saturating_add(REJECTED_RETRY);
    if waiting && (state.rejected || !paired) {
        return Outcome::Idle;
    }
    if !attest.supported() {
        return Outcome::Unsupported;
    }
    let mut result = attempt(state, ids, attest, gate);
    if matches!(result, Err(Failure::NewKey)) {
        // Once with a new key; the gate may have forgotten the old one.
        state.forget_key();
        result = attempt(state, ids, attest, gate);
    }
    match result {
        Ok(()) => {
            state.vouched = ids.to_vec();
            state.vouched_at = now;
            state.failures = 0;
            state.retry_at = 0;
            state.rejected = false;
            Outcome::Vouched
        }
        Err(Failure::Unsupported) => Outcome::Unsupported,
        Err(Failure::Rejected) => {
            state.forget_key();
            state.rejected = true;
            state.failed(now, REJECTED_RETRY);
            Outcome::Failed("the gate refused this app's attestation".into())
        }
        Err(Failure::NewKey) => {
            state.forget_key();
            state.failed(now, backoff(state.failures + 1));
            Outcome::Failed("the gate did not accept a new key".into())
        }
        Err(Failure::Later(why)) => {
            state.failed(now, backoff(state.failures + 1));
            Outcome::Failed(why)
        }
    }
}

fn attempt(
    state: &mut State,
    ids: &[String],
    attest: &impl AppAttest,
    gate: &impl Gate,
) -> Result<(), Failure> {
    let key_id = register(state, attest, gate)?;
    for chunk in chunks(ids) {
        let challenge = challenge(gate)?;
        let assertion = match attest.assertion(&key_id, &vouch_hash(&challenge, chunk)) {
            Ok(assertion) => assertion,
            Err(AttestError::InvalidKey) => return Err(Failure::NewKey),
            Err(AttestError::Unsupported) => return Err(Failure::Unsupported),
            Err(e) => {
                return Err(Failure::Later(format!(
                    "App Attest assertion failed: {e:?}"
                )));
            }
        };
        let body = serde_json::to_value(Vouch::new(&key_id, &assertion, &challenge, chunk))
            .map_err(|e| Failure::Later(e.to_string()))?;
        let (status, answer) = gate.post("/v1/vouch", Some(body)).map_err(Failure::Later)?;
        let answer: Answer = serde_json::from_value(answer).unwrap_or_default();
        if !(status == 200 && answer.status == "admitted") {
            return Err(match refusal(status, &answer) {
                Refusal::NewKey => Failure::NewKey,
                // An assertion is not an attestation; only a new key helps.
                Refusal::Rejected => Failure::NewKey,
                Refusal::Later => {
                    Failure::Later(format!("the gate answered {status} {}", answer.status))
                }
            });
        }
    }
    Ok(())
}

/// The registered key id, registering a key first when there is none.
fn register(
    state: &mut State,
    attest: &impl AppAttest,
    gate: &impl Gate,
) -> Result<String, Failure> {
    if let (Some(key_id), true) = (&state.key_id, state.registered) {
        return Ok(key_id.clone());
    }
    let key_id = match &state.key_id {
        Some(key_id) => key_id.clone(),
        None => {
            let key_id = attest.generate_key().map_err(|e| match e {
                AttestError::Unsupported => Failure::Unsupported,
                e => Failure::Later(format!("App Attest could not make a key: {e:?}")),
            })?;
            state.key_id = Some(key_id.clone());
            state.registered = false;
            key_id
        }
    };
    let challenge = challenge(gate)?;
    let hash = register_hash(&challenge)
        .ok_or_else(|| Failure::Later("the gate sent an unreadable challenge".into()))?;
    let attestation = match attest.attest_key(&key_id, &hash) {
        Ok(attestation) => attestation,
        Err(AttestError::ServerUnavailable) => {
            return Err(Failure::Later(
                "Apple's App Attest service is unavailable".into(),
            ));
        }
        Err(AttestError::Unsupported) => return Err(Failure::Unsupported),
        // Apple: for any other error, discard the key and make a new one.
        Err(e) => {
            state.forget_key();
            return Err(Failure::Later(format!(
                "App Attest could not attest the key: {e:?}"
            )));
        }
    };
    let body = serde_json::to_value(Register::new(&key_id, &attestation, &challenge))
        .map_err(|e| Failure::Later(e.to_string()))?;
    let (status, answer) = gate
        .post("/v1/attest/register", Some(body))
        .map_err(Failure::Later)?;
    let answer: Answer = serde_json::from_value(answer).unwrap_or_default();
    if status == 200 && answer.status == "registered" {
        state.registered = true;
        return Ok(key_id);
    }
    Err(match refusal(status, &answer) {
        Refusal::Rejected => Failure::Rejected,
        _ => Failure::Later(format!("the gate answered {status} {}", answer.status)),
    })
}

fn challenge(gate: &impl Gate) -> Result<String, Failure> {
    let (status, answer) = gate
        .post("/v1/attest/challenge", None)
        .map_err(Failure::Later)?;
    if status != 200 {
        return Err(Failure::Later(format!(
            "the gate answered {status} to a challenge"
        )));
    }
    serde_json::from_value::<Challenge>(answer)
        .map(|c| c.challenge)
        .map_err(|_| Failure::Later("the gate sent no challenge".into()))
}

/// The gate over HTTPS, driven on the shared client runtime.
pub(crate) struct HttpGate {
    origin: String,
    http: reqwest::Client,
}

impl HttpGate {
    pub(crate) fn new(origin: &str) -> io::Result<Self> {
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            origin: origin.trim_end_matches('/').to_owned(),
            http,
        })
    }
}

impl Gate for HttpGate {
    fn post(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), String> {
        let runtime = ox_host_web::client::runtime().map_err(|e| e.to_string())?;
        let request = self.http.post(format!("{}{path}", self.origin));
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        runtime.block_on(async move {
            let answer = request
                .send()
                .await
                .map_err(|e| format!("could not reach the gate: {}", e.without_url()))?;
            let status = answer.status().as_u16();
            let body = answer.json().await.unwrap_or(serde_json::Value::Null);
            Ok((status, body))
        })
    }
}

/// The saved state, or a fresh one when there is none or it is unreadable.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn load(path: &Path) -> State {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Replace the saved state in one step.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn save(path: &Path, state: &State) -> io::Result<()> {
    let temporary = path.with_extension("json.new");
    std::fs::write(&temporary, serde_json::to_vec(state)?)?;
    std::fs::rename(&temporary, path)
}

/// Start the vouching thread, or nudge it. `paired` after a new pairing.
#[cfg(target_os = "ios")]
pub(crate) fn wake(paired: bool) {
    use std::sync::{OnceLock, mpsc};
    static NUDGE: OnceLock<Option<mpsc::Sender<bool>>> = OnceLock::new();
    let nudge = NUDGE.get_or_init(|| {
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new()
            .name("ox-relay-vouch".into())
            .spawn(move || drive(receive))
            .map_err(|e| eprintln!("OX: relay gate vouching did not start: {e}"))
            .ok()
            .map(|_| send)
    });
    if let Some(nudge) = nudge {
        let _ = nudge.send(paired);
    }
}

/// Run on every nudge and at least hourly, so a day's vouch is not missed
/// while the app is in use. Runs that are not due touch no network.
#[cfg(target_os = "ios")]
fn drive(nudges: std::sync::mpsc::Receiver<bool>) {
    use std::sync::mpsc::RecvTimeoutError;
    const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(60 * 60);
    let Ok(mut paired) = nudges.recv() else {
        return;
    };
    loop {
        while let Ok(more) = nudges.try_recv() {
            paired |= more;
        }
        // Wake for a pending retry, not only on the hourly check.
        let sleep = once(paired).unwrap_or(CHECK_EVERY.as_secs());
        paired = match nudges.recv_timeout(std::time::Duration::from_secs(sleep)) {
            Ok(paired) => paired,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

/// One run. Returns how long to sleep before the next, when the state was read.
#[cfg(target_os = "ios")]
fn once(paired: bool) -> Option<u64> {
    const CHECK_EVERY: u64 = 60 * 60;
    let mut sleep = None;
    let result = (|| -> io::Result<Outcome> {
        let own = own_endpoint_id(&crate::endpoint_key()?);
        let hosts = crate::credentials::hosts()?;
        let ids = vouch_ids(
            &own,
            hosts
                .iter()
                .filter(|host| !host.legacy)
                .map(|host| host.origin.as_str()),
        );
        let path = crate::storage::path(STATE_FILE)?;
        let mut state = load(&path);
        let before = state.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let gate = HttpGate::new(ox_host_web::relay::OX_GATE)?;
        let outcome = run(&mut state, &ids, now, paired, &ios::Device, &gate);
        sleep = Some(sleep_for(&state, now, CHECK_EVERY));
        if state != before {
            save(&path, &state)?;
            crate::storage::protect(&path)?;
        }
        Ok(outcome)
    })();
    match result {
        Ok(Outcome::Failed(why)) => eprintln!("OX: relay gate vouch failed: {why}"),
        Err(e) => eprintln!("OX: relay gate vouch failed: {e}"),
        Ok(_) => {}
    }
    sleep
}
