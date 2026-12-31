//! Native paired client of a host's remote API, reached by the host's key.
use crate::devices::{ClientIdentity, platform};
use crate::terminal_protocol::{
    ClientTheme, Control, Event, Input, MAX_OUTPUT_BYTES, Offers, OpenTerminal, ReplaceOutcome,
    TERMINAL_PROTOCOLS, TerminalNotice, VersionedOpenTerminal, WireViewport,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use futures_util::{SinkExt, Stream, StreamExt};
use ox_desk_core::host_protocol::Scope;
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use reqwest::header;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    os::unix::net::UnixStream,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{
        Error as WebSocketError, Message, client::IntoClientRequest, protocol::WebSocketConfig,
    },
};

const COOKIE: &str = "__Host-ox-device";
pub(crate) type Socket = WebSocketStream<MaybeTlsStream<Wire>>;
const LIMIT: usize = 64 * 1024 * 1024;
/// What a client is told by a host that does not compress its session socket.
pub(crate) const UPDATE_HOST: &str = "This host runs an older OX that does not compress sessions. Update OX on the host, then reconnect.";

mod operator;
pub use operator::Operator;

/// Accepts and normalizes exactly the canonical address of an OX host: its
/// key (`iroh://…`). Shared with the phone's paired-host store so both sides
/// judge a stored origin the same way.
pub use crate::pairing::host_origin as canonical_origin;

/// The host's answer to `PairedClient::edit_project`: the same data as
/// `Server::Projects`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ProjectEditReply {
    /// The project created or changed; absent after a delete or a repair.
    #[serde(default)]
    pub project: Option<String>,
    pub projects: Vec<ox_desk_core::host_protocol::Project>,
    /// What a repair kept and dropped. Empty for other edits.
    #[serde(default)]
    pub notes: Vec<String>,
    /// The projects file's revision after this edit.
    #[serde(default)]
    pub revision: Option<u64>,
    /// The host's default route for new threads after this edit. Read it only from a
    /// host that lists `NEW_THREAD_ROUTE`: there, absent means none is set.
    #[serde(default)]
    pub new_thread_route: Option<ox_desk_core::runtime::Route>,
}

/// A settings request sends this header as `1` to ask for the next settings
/// nonce, and a host that gives one returns it in the same header of the reply.
/// An older host ignores the request header and returns none.
pub(crate) const NEXT_NONCE_HEADER: &str = "x-ox-next-nonce";
/// On a settings refusal: the host did not hold the nonce, so nothing ran.
pub(crate) const STALE_NONCE_HEADER: &str = "x-ox-stale-nonce";
/// How long a nonce from a settings reply is used. The host holds each for 60
/// seconds from when it issued it; the margin covers the reply's journey.
const NEXT_NONCE_LIFE: Duration = Duration::from_secs(45);
/// How long the host keeps a nonce it issued, used or not. Until then it
/// counts against the host's limit of challenges outstanding per device.
const HOST_NONCE_LIFE: Duration = Duration::from_secs(60);
/// The most next nonces held or asked for per pairing. The host allows 8
/// outstanding challenges per device; two leave room for every other request.
const NEXT_NONCES: usize = 2;
static NEXT_NONCES_HELD: Mutex<Option<HashMap<String, NonceBook>>> = Mutex::new(None);

/// One pairing's settings nonces from earlier replies, and its requests out
/// now that asked for one. Both count against [`NEXT_NONCES`], so requests
/// running at once never make the host issue more than that.
#[derive(Default)]
struct NonceBook {
    /// Nonces the host issued and may still hold, with when. `None` is one
    /// this client cannot use but the host may hold: a request that asked for
    /// a next nonce and never heard back, or that spent a held nonce and may
    /// never have arrived. It counts until the host would have let it go.
    held: Vec<(Option<String>, Instant)>,
    asking: usize,
}

impl NonceBook {
    /// Nonces the host no longer holds stop counting.
    fn expire(&mut self, now: Instant) {
        self.held
            .retain(|(_, at)| now.saturating_duration_since(*at) < HOST_NONCE_LIFE);
    }

    /// The youngest held nonce, while it is young enough to use, and when it
    /// was issued. An older one stays counted until the host has let it go.
    fn take(&mut self, now: Instant) -> Option<(String, Instant)> {
        self.expire(now);
        let index = self.held.iter().rposition(|(nonce, at)| {
            nonce.is_some() && now.saturating_duration_since(*at) < NEXT_NONCE_LIFE
        })?;
        let (nonce, at) = self.held.remove(index);
        nonce.map(|nonce| (nonce, at))
    }

    /// Whether a request may ask for one more nonce; if so it is counted until
    /// it is answered or lost.
    fn ask(&mut self, now: Instant) -> bool {
        self.expire(now);
        let room = self.held.len() + self.asking < NEXT_NONCES;
        self.asking += usize::from(room);
        room
    }

    /// The host answered. A next nonce it gave is held.
    fn answered(&mut self, asked: bool, nonce: Option<String>, now: Instant) {
        if asked {
            self.asking = self.asking.saturating_sub(1);
        }
        if let Some(nonce) = nonce {
            self.held.push((Some(nonce), now));
        }
    }

    /// No answer came: the host may have issued the next nonce it was asked
    /// for, and may still hold the nonce the request spent.
    fn lost(&mut self, asked: bool, spent: Option<Instant>, now: Instant) {
        if asked {
            self.asking = self.asking.saturating_sub(1);
            self.held.push((None, now));
        }
        if let Some(at) = spent {
            self.held.push((None, at));
        }
    }
}

/// One settings request's use of its pairing's [`NonceBook`]: the held nonce
/// it spends, if any, and whether it asks for the next one. Dropped without
/// an answer, it counts both as still held by the host.
struct NonceTicket {
    key: String,
    nonce: Option<String>,
    spent: Option<Instant>,
    asked: bool,
    settled: bool,
}

impl NonceTicket {
    fn new(key: String, use_held: bool) -> Self {
        let now = Instant::now();
        let mut books = NEXT_NONCES_HELD.lock().unwrap();
        let book = books
            .get_or_insert_default()
            .entry(key.clone())
            .or_default();
        let (nonce, spent) = match use_held.then(|| book.take(now)).flatten() {
            Some((nonce, at)) => (Some(nonce), Some(at)),
            None => (None, None),
        };
        let asked = book.ask(now);
        Self {
            key,
            nonce,
            spent,
            asked,
            settled: false,
        }
    }

    /// Record the host's answer and the next nonce it carried, if any. A
    /// pairing forgotten meanwhile keeps none.
    fn answered(mut self, nonce: Option<String>) {
        self.settled = true;
        let asked = self.asked;
        with_book(&self.key, |book| {
            book.answered(asked, nonce, Instant::now())
        });
    }
}

impl Drop for NonceTicket {
    fn drop(&mut self) {
        if !self.settled {
            let (asked, spent) = (self.asked, self.spent);
            with_book(&self.key, |book| book.lost(asked, spent, Instant::now()));
        }
    }
}

fn with_book(key: &str, update: impl FnOnce(&mut NonceBook)) {
    if let Some(book) = NEXT_NONCES_HELD
        .lock()
        .unwrap()
        .as_mut()
        .and_then(|books| books.get_mut(key))
    {
        update(book);
    }
}

/// How one signed settings attempt ended without a reply.
enum SettingsAttempt {
    /// The host refused a nonce it did not hold and ran nothing.
    Stale,
    Failed(io::Error),
}

/// How long after the upgrade a socket's first message may still be sent on
/// it. The host closes a socket whose first message has not come in 5
/// seconds (`bridge::session`); the margin is for the message's own journey.
const FIRST_MESSAGE: Duration = Duration::from_secs(3);

pub fn runtime() -> io::Result<&'static tokio::runtime::Runtime> {
    static RT: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| io::Error::other(e.clone()))
}

// The code is deliberately kept out of URL queries, command lines and diagnostics.
pub struct Invitation {
    pub origin: String,
    code: String,
    target: Option<crate::phone_link::SessionTarget>,
    brand: Option<crate::pairing::RelayBrand>,
}
impl Invitation {
    pub fn parse(address: &str, manual: &str) -> io::Result<Self> {
        let invitation = crate::phone_link::parse_invitation(address, manual)?;
        Ok(Self {
            origin: invitation.origin,
            code: invitation.code,
            target: invitation.target,
            brand: crate::pairing::RelayBrand::from_address(address.trim_start()),
        })
    }

    /// Check a camera payload against the native pairing form’s invitation parser.
    pub fn is_qr_payload(text: &str) -> bool {
        text.contains('#') && Self::parse(text, "").is_ok()
    }

    /// The scoped conversation this invitation names, if it names one.
    pub fn target(&self) -> Option<&str> {
        self.target.as_ref().map(|target| target.as_str())
    }
}

/// Store only in the OS credential store or its private Linux fallback.
#[derive(Serialize, Deserialize)]
pub struct Credential {
    origin: String,
    key: SavedKey,
    token: String,
    /// What the redeemed invitation granted, when the host said so. Not saved.
    #[serde(skip)]
    grants: Option<crate::Grants>,
    /// The host's display name from the pairing reply, when it sent one.
    /// Not saved here; the caller stores it with the paired host.
    #[serde(skip)]
    host_name: Option<String>,
}

/// A saved credential defect that is decidable from the stored value alone.
///
/// These are the only local failures the phone may treat as permanent: a
/// software key its own decoder rejects, and a token its own cookie encoder
/// rejects. A missing Secure Enclave key, a Keychain error, a network answer
/// and a temporary access failure are deliberately not represented here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalCorruption {
    /// The saved software signing key is not a valid P-256 signing key.
    SigningKey,
    /// The saved device token cannot be sent as an authentication cookie.
    Cookie,
}

#[derive(Clone)]
pub struct PairedClient {
    identity: ClientIdentity,
    origin: String,
    local_pairing_id: String,
    key: DeviceKey,
    cookie: header::HeaderValue,
    settings_slots: std::sync::Arc<tokio::sync::Semaphore>,
    /// A terminal challenge fetched for a terminal that was prepared and
    /// then not opened, and when it was issued. The next terminal uses it.
    spare_terminal: std::sync::Arc<std::sync::Mutex<Option<(String, std::time::Instant)>>>,
}
/// How long a spare terminal challenge is used. The host keeps one for 60
/// seconds; the margin is for the request's journey.
const SPARE_CHALLENGE: Duration = Duration::from_secs(45);
/// The byte stream under a socket: one QUIC stream to a host addressed by
/// its key.
pub(crate) type Wire = crate::iroh_link::Stream;

/// A host's answer to one request, whichever way it travelled.
struct Answer {
    status: reqwest::StatusCode,
    headers: header::HeaderMap,
    body: Vec<u8>,
}
impl Answer {
    fn json(&self) -> io::Result<Value> {
        serde_json::from_slice(&self.body).map_err(io::Error::other)
    }
    /// The device credential a pairing answer sets.
    fn credential(&self) -> io::Result<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok()?.split(';').next()?.split_once('='))
            .find(|(k, t)| *k == COOKIE && B64.decode(t).is_ok_and(|b| b.len() == 32))
            .map(|(_, token)| token.to_owned())
            .ok_or_else(|| io::Error::other("The host did not return a device credential"))
    }
}

/// `POST /api/{path}` with a JSON body to the host addressed by `origin`,
/// over a stream of its own.
async fn send(
    origin: &str,
    path: &str,
    cookie: Option<&header::HeaderValue>,
    data: &Value,
    timeout: Option<Duration>,
    identity: Option<&ClientIdentity>,
) -> io::Result<Answer> {
    send_with(origin, path, cookie, data, timeout, identity, &[]).await
}

/// [`send`] with extra request headers.
async fn send_with(
    origin: &str,
    path: &str,
    cookie: Option<&header::HeaderValue>,
    data: &Value,
    timeout: Option<Duration>,
    identity: Option<&ClientIdentity>,
    extra: &[(&'static str, &'static str)],
) -> io::Result<Answer> {
    #[cfg(any(test, feature = "fixture-transport"))]
    fixture_transport::register(origin);
    let answer = crate::iroh_link::post(
        origin,
        path,
        cookie,
        serde_json::to_vec(data)?,
        timeout.unwrap_or(Duration::from_secs(12)),
        identity,
        extra,
    )
    .await?;
    Ok(Answer {
        status: answer.status,
        headers: answer.headers,
        body: answer.body.to_vec(),
    })
}
async fn checked(answer: io::Result<Answer>, denied: &str) -> io::Result<Answer> {
    let answer = answer?;
    status_result(answer.status, denied)?;
    Ok(answer)
}

fn websocket_error(error: WebSocketError) -> io::Error {
    match error {
        WebSocketError::Io(error) => error,
        WebSocketError::ConnectionClosed => io::Error::new(io::ErrorKind::UnexpectedEof, error),
        _ => io::Error::other(error),
    }
}

/// Preserve the kind of HTTP conflicts for callers that can recover from them.
fn status_result(status: reqwest::StatusCode, denied: &str) -> io::Result<()> {
    match status {
        s if s.is_success() => Ok(()),
        reqwest::StatusCode::BAD_REQUEST => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The OX host did not accept this request.",
        )),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::UNPROCESSABLE_ENTITY => {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This host does not recognize the request. Update OX on the host and try again.",
            ))
        }
        reqwest::StatusCode::TOO_MANY_REQUESTS => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The host is busy. Try again shortly.",
        )),
        reqwest::StatusCode::FORBIDDEN => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            denied.to_owned(),
        )),
        s @ reqwest::StatusCode::CONFLICT => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("OX host returned {s}"),
        )),
        s => Err(io::Error::other(format!("OX host returned {s}"))),
    }
}
#[derive(Serialize, Deserialize)]
enum SavedKey {
    Software(String),
    #[cfg(target_os = "macos")]
    Enclave(String),
}
#[derive(Clone)]
enum DeviceKey {
    Software(SigningKey),
    #[cfg(target_os = "macos")]
    Enclave(security_framework::key::SecKey),
}
impl DeviceKey {
    fn generate() -> io::Result<(Self, SavedKey)> {
        #[cfg(target_os = "macos")]
        {
            use security_framework::{
                item::Location,
                key::{GenerateKeyOptions, KeyType, SecKey, Token},
            };
            let mut options = GenerateKeyOptions::default();
            options
                .set_key_type(KeyType::ec_sec_prime_random())
                .set_size_in_bits(256)
                .set_token(Token::SecureEnclave)
                .set_location(Location::DataProtectionKeychain)
                .set_label("OX paired desktop");
            if let Ok(key) = SecKey::new(&options) {
                let id = key.application_label().ok_or_else(|| {
                    let _ = key.delete();
                    io::Error::other("Keychain did not return a device key reference")
                })?;
                return Ok((Self::Enclave(key), SavedKey::Enclave(B64.encode(id))));
            }
        }
        Ok(Self::software())
    }
    fn software() -> (Self, SavedKey) {
        let key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let saved = SavedKey::Software(B64.encode(key.to_bytes()));
        (Self::Software(key), saved)
    }
    fn decode_software_key(text: &str) -> Option<SigningKey> {
        B64.decode(text)
            .ok()
            .and_then(|bytes| SigningKey::from_slice(&bytes).ok())
    }

    fn load(saved: &SavedKey) -> io::Result<Self> {
        match saved {
            SavedKey::Software(text) => Self::decode_software_key(text)
                .map(Self::Software)
                .ok_or_else(|| io::Error::other("Invalid saved device key")),
            #[cfg(target_os = "macos")]
            SavedKey::Enclave(id) => {
                use security_framework::item::{
                    ItemSearchOptions, KeyClass, Reference, SearchResult,
                };
                let id = B64.decode(id).map_err(io::Error::other)?;
                ItemSearchOptions::new()
                    .key_class(KeyClass::private())
                    .application_label(&id)
                    .ignore_legacy_keychains()
                    .load_refs(true)
                    .search()
                    .map_err(|err| {
                        if err.code() == -25300 {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "The paired Secure Enclave key is missing",
                            )
                        } else {
                            io::Error::other(err)
                        }
                    })?
                    .into_iter()
                    .find_map(|result| match result {
                        SearchResult::Ref(Reference::Key(key)) => Some(Self::Enclave(key)),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            "The paired Secure Enclave key is missing",
                        )
                    })
            }
        }
    }
    fn discard(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if let Self::Enclave(key) = self {
            return match key.delete() {
                Err(err) if err.code() == -25300 => Ok(()),
                result => result.map_err(io::Error::other),
            };
        }
        Ok(())
    }
    fn public(&self) -> io::Result<String> {
        match self {
            Self::Software(key) => {
                Ok(B64.encode(key.verifying_key().to_encoded_point(false).as_bytes()))
            }
            #[cfg(target_os = "macos")]
            Self::Enclave(key) => key
                .public_key()
                .and_then(|k| k.external_representation())
                .map(|p| B64.encode(p.bytes()))
                .ok_or_else(|| io::Error::other("Cannot read public device key")),
        }
    }
    fn sign(&self, text: &str) -> io::Result<String> {
        let sig: Signature = match self {
            Self::Software(key) => key.sign(text.as_bytes()),
            #[cfg(target_os = "macos")]
            Self::Enclave(key) => {
                let der = key
                    .create_signature(
                        security_framework::key::Algorithm::ECDSASignatureMessageX962SHA256,
                        text.as_bytes(),
                    )
                    .map_err(|e| io::Error::other(e.to_string()))?;
                Signature::from_der(&der).map_err(io::Error::other)?
            }
        };
        Ok(B64.encode(sig.to_bytes()))
    }
}
#[path = "../../../src/version.rs"]
mod version;

fn built_identity() -> ClientIdentity {
    ClientIdentity::new(Some(platform()), Some(version::VERSION))
}

pub async fn register(invite: Invitation, label: &str) -> io::Result<Credential> {
    register_kind(invite, label, "desktop", None, &built_identity()).await
}
/// Pair a native phone with the same permissions and sender surface as the web phone.
pub async fn register_phone(
    invite: Invitation,
    label: &str,
    identity: &ClientIdentity,
) -> io::Result<Credential> {
    register_kind(invite, label, "phone", None, identity).await
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) async fn register_as(
    invite: Invitation,
    label: &str,
    source: Option<&str>,
) -> io::Result<Credential> {
    register_kind(invite, label, "desktop", source, &built_identity()).await
}

/// The role a pairing request names: a device of `kind`, or with a `source`
/// host, a worker link.
fn asked(kind: &str, source: Option<&str>) -> Value {
    match source {
        Some(source) => json!({"role": "worker", "source": source}),
        None => json!({"role": "device", "kind": kind}),
    }
}

/// The same request in the shape hosts before invitation grants read.
fn legacy_asked(payload: &mut Value) {
    let Some(fields) = payload.as_object_mut() else {
        return;
    };
    let class = match fields.remove("role").as_ref().and_then(Value::as_str) {
        Some("worker") => json!("host"),
        _ => fields.remove("kind").unwrap_or(json!("desktop")),
    };
    fields.remove("kind");
    fields.insert("class".into(), class);
}

/// Send a pairing request; a host from before invitation grants refuses the
/// `role` field as unknown (422), and gets the older `class` field instead.
async fn send_pairing(
    origin: &str,
    path: &str,
    mut payload: Value,
    identity: &ClientIdentity,
) -> io::Result<Answer> {
    let answer = send(origin, path, None, &payload, None, Some(identity)).await?;
    if answer.status != reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        return Ok(answer);
    }
    legacy_asked(&mut payload);
    send(origin, path, None, &payload, None, Some(identity)).await
}

async fn register_kind(
    invite: Invitation,
    label: &str,
    kind: &str,
    source: Option<&str>,
    identity: &ClientIdentity,
) -> io::Result<Credential> {
    #[cfg(any(test, feature = "fixture-transport"))]
    let (key, saved) = if fixture_transport::enabled() {
        DeviceKey::software()
    } else {
        DeviceKey::generate()?
    };
    #[cfg(not(any(test, feature = "fixture-transport")))]
    let (key, saved) = DeviceKey::generate()?;
    let result: io::Result<(String, Option<crate::Grants>, Option<String>)> = async {
        let (message, refusal) = if let Some(source) = source {
            (format!("{}.host.{source}", invite.code),
             "Host link was refused. The invitation does not link another host, or it was used or expired. On the receiving host, run ox host pair with --worker-host, --commands or both for a fresh one.")
        } else {
            (invite.code.clone(),
             "Pairing was refused. The invitation was used, expired or does not allow a device. Get a fresh one with ox host pair.")
        };
        let mut payload = asked(kind, source);
        payload["code"] = json!(invite.code);
        payload["signature"] = json!(key.sign(&message)?);
        payload["key"] = json!(key.public()?);
        payload["label"] = json!(label);
        let address = match invite.brand {
            Some(brand) => brand.share_origin(&invite.origin),
            None => invite.origin.clone(),
        };
        let answer = checked(send_pairing(&address, "pair", payload, identity).await, refusal).await?;
        // Hosts before invitation grants answer with no body.
        let reply = answer.json().ok();
        let grants = reply
            .as_ref()
            .and_then(|v| serde_json::from_value(v["grants"].clone()).ok());
        let host_name = reply
            .as_ref()
            .and_then(|v| v["host_name"].as_str())
            .filter(|name| !name.trim().is_empty() && name.chars().count() <= 128)
            .map(str::to_owned);
        Ok((answer.credential()?, grants, host_name))
    }.await;
    let (token, grants, host_name) = result.inspect_err(|_| {
        let _ = key.discard();
    })?;
    Ok(Credential {
        origin: invite.origin,
        key: saved,
        token,
        grants,
        host_name,
    })
}
impl Credential {
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// What the invitation this credential came from granted, when the host
    /// reported it. A host from before invitation grants does not.
    pub fn invitation_grants(&self) -> Option<crate::Grants> {
        self.grants
    }

    /// The host's display name as it answered the pairing: its profile name
    /// or its hostname. A host from before this field does not send it.
    pub fn host_name(&self) -> Option<&str> {
        self.host_name.as_deref()
    }

    /// A deterministic local defect, if this saved credential has one.
    ///
    /// Only the two checks [`PairedClient::new`] performs on local data are
    /// classified. A Secure Enclave reference is never classified: whether a
    /// key is missing is a Keychain answer, not a property of the stored
    /// credential, and platform errors other than a missing key leave the
    /// outcome unclear.
    pub fn local_corruption(&self) -> Option<LocalCorruption> {
        match &self.key {
            SavedKey::Software(text) => {
                if DeviceKey::decode_software_key(text).is_none() {
                    return Some(LocalCorruption::SigningKey);
                }
            }
            // Whether a Secure Enclave key is missing is a Keychain answer,
            // not a property of the stored bytes.
            #[cfg(target_os = "macos")]
            SavedKey::Enclave(_) => {}
        }
        let cookie = header::HeaderValue::from_str(&format!("{COOKIE}={}", self.token));
        if cookie.is_err() {
            return Some(LocalCorruption::Cookie);
        }
        None
    }

    /// An opaque, non-secret identifier for this pairing. It scopes private
    /// local state, including composer drafts, so a new pairing never reads
    /// what the previous one left on the phone.
    pub fn identity(&self) -> String {
        let digest = Sha256::digest(self.token.as_bytes());
        digest[..16].iter().fold(String::new(), |mut text, byte| {
            use std::fmt::Write as _;
            let _ = write!(text, "{byte:02x}");
            text
        })
    }

    pub fn discard_key(&self) -> io::Result<()> {
        match DeviceKey::load(&self.key) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result?.discard(),
        }
    }
}

/// The address the host holds for one tapped approval.
///
/// A live ask is either on an existing thread, or a supported new-session
/// draft whose address is its scope alone. The app compares this against the
/// ask it is displaying before it opens anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalLookup {
    Available {
        scope: Scope,
        thread: Option<String>,
    },
    /// Unknown, already resolved or no longer reachable on this host.
    Unavailable,
}

/// Enrol in a host whose pairing window the operator opened, instead of
/// carrying an invitation to it. The host only queues the request: the
/// operator there accepts it, and this waits for that decision.
pub async fn register_phone_window(
    address: &str,
    label: &str,
    identity: &ClientIdentity,
) -> io::Result<Credential> {
    let origin = crate::pairing::window_origin(address)?;
    register_window_kind(&origin, label, "phone", None, identity).await
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) async fn register_window(
    origin: &str,
    label: &str,
    source: Option<&str>,
) -> io::Result<Credential> {
    register_window_kind(origin, label, "desktop", source, &built_identity()).await
}

async fn register_window_kind(
    origin: &str,
    label: &str,
    kind: &str,
    source: Option<&str>,
    identity: &ClientIdentity,
) -> io::Result<Credential> {
    let canonical = crate::pairing::iroh_origin(origin)
        .ok_or_else(|| io::Error::other("Invalid OX host key"))?;
    let (key, saved) = DeviceKey::generate()?;
    let result: io::Result<String> = async {
        let mut payload = asked(kind, source);
        payload["key"] = json!(key.public()?);
        payload["label"] = json!(label);
        let response = checked(
            send_pairing(origin, "pair/window", payload, identity).await,
            "That host is not waiting for a device to pair. Open a pairing window there and try again.",
        )
        .await?;
        let request = response.json()?;
        let id = request["request"]
            .as_str()
            .ok_or_else(|| io::Error::other("The host did not name the pairing request"))?;
        // The phone and the desktop both wrap this in a one-minute settings
        // request, so wait inside that rather than outliving the caller.
        let until = std::time::Instant::now() + Duration::from_secs(50);
        loop {
            let poll = json!({"request": id});
            let response = send(&canonical, "pair/window/poll", None, &poll, None, None)
                .await
                .map_err(|e| io::Error::new(io::ErrorKind::NotConnected, e))?;
            if response.status == reqwest::StatusCode::NO_CONTENT {
                return response.credential();
            }
            if response.status != reqwest::StatusCode::ACCEPTED {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "The host declined this device or the request expired.",
                ));
            }
            if std::time::Instant::now() >= until {
                // Withdraw the request so an operator who reads it later does
                // not register a device whose credential nobody can collect.
                let cancel = json!({"request": id});
                let _ = send(origin, "pair/window/cancel", None, &cancel, None, None).await;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("No one accepted this device on {origin} within a minute. Ask for a fresh pairing window there and try again."),
                ));
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    }
    .await;
    let token = result.inspect_err(|_| {
        let _ = key.discard();
    })?;
    Ok(Credential {
        origin: canonical,
        key: saved,
        token,
        grants: None,
        host_name: None,
    })
}
impl PairedClient {
    /// Resolve one opaque notification reference to the live ask's address.
    ///
    /// The request is a normal signed, cookie-authenticated settings request.
    /// The reference is checked here too, but the host is authoritative.
    pub async fn lookup_approval(&self, reference: &str) -> io::Result<ApprovalLookup> {
        if !crate::approval_ref::is_ref(reference) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid approval reference",
            ));
        }
        let response = self
            .settings(json!({"action":"lookup_approval","reference":reference}))
            .await?;
        match response["status"].as_str() {
            Some("available") => {
                let scope: Scope = serde_json::from_value(response["scope"].clone())
                    .map_err(|_| io::Error::other("Invalid approval address"))?;
                let thread = match &response["thread"] {
                    Value::Null => None,
                    Value::String(thread)
                        if !thread.is_empty()
                            && thread.len() <= 256
                            && !thread.chars().any(char::is_control) =>
                    {
                        Some(thread.clone())
                    }
                    _ => return Err(io::Error::other("Invalid approval address")),
                };
                Ok(ApprovalLookup::Available { scope, thread })
            }
            Some("unavailable") => Ok(ApprovalLookup::Unavailable),
            _ => Err(io::Error::other("Unexpected approval lookup response")),
        }
    }
    pub async fn worker_request(&self, call: Value) -> io::Result<Value> {
        let request = call.to_string();
        let proof = self.proof("worker", Some(&request)).await?;
        self.post(
            "worker-link",
            json!({"request":request,"proof":proof}),
            "Worker link was revoked or is no longer valid.",
            Duration::from_secs(12),
        )
        .await
    }
    /// One call on the receiving host's shell service, under this link's
    /// command grant. `name` is how the caller knows that host, for errors.
    pub async fn host_shell(&self, request: &str, name: &str) -> io::Result<Value> {
        let proof = self.proof("worker", Some(request)).await?;
        let answer = send(
            &self.origin,
            "host-shell",
            Some(&self.cookie),
            &json!({"request":request,"proof":proof}),
            // The receiver waits up to 20 s for output (`host_shell::MAX_WAIT_MS`).
            Some(Duration::from_secs(40)),
            None,
        )
        .await?;
        let status = answer.status;
        let body: Value = answer.json().unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let said = body["error"].as_str().map(str::to_owned);
        Err(match status {
            // A host from before the command grant has no such route.
            reqwest::StatusCode::NOT_FOUND if said.is_none() => io::Error::new(
                io::ErrorKind::Unsupported,
                format!("Update OX on {name} to run commands there."),
            ),
            reqwest::StatusCode::FORBIDDEN => io::Error::new(
                io::ErrorKind::PermissionDenied,
                said.unwrap_or_else(|| {
                    format!("{name} does not let this host run commands there.")
                }),
            ),
            _ => io::Error::other(said.unwrap_or_else(|| format!("{name} answered {status}."))),
        })
    }
    pub async fn revoke_self(&self) -> io::Result<()> {
        let devices = self.settings(json!({"action":"devices"})).await?;
        let id = devices["self"]
            .as_str()
            .ok_or_else(|| io::Error::other("Host did not identify this desktop"))?;
        self.settings(json!({"action":"revoke_device","id":id}))
            .await?;
        Ok(())
    }
    pub fn new(origin: &str, credential: &Credential) -> io::Result<Self> {
        let origin = crate::pairing::host_origin(origin)
            .ok_or_else(|| io::Error::other("Invalid saved host address"))?;
        if origin != credential.origin {
            return Err(io::Error::other(
                "This device credential belongs to another host address",
            ));
        }
        let key = DeviceKey::load(&credential.key)?;
        let mut cookie = header::HeaderValue::from_str(&format!("{COOKIE}={}", credential.token))
            .map_err(io::Error::other)?;
        cookie.set_sensitive(true);
        Ok(Self {
            origin,
            local_pairing_id: credential.identity(),
            key,
            cookie,
            identity: built_identity(),
            settings_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
            spare_terminal: Default::default(),
        })
    }

    pub fn with_identity(mut self, identity: ClientIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// The host key address bound to this paired client.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// A local storage key for this credential's per-pairing preferences.
    pub fn local_pairing_id(&self) -> &str {
        &self.local_pairing_id
    }
    pub(crate) async fn post(
        &self,
        path: &str,
        data: Value,
        denied: &str,
        timeout: Duration,
    ) -> io::Result<Value> {
        let identity = (path == "challenge").then_some(&self.identity);
        let sent = send(
            &self.origin,
            path,
            Some(&self.cookie),
            &data,
            Some(timeout),
            identity,
        );
        checked(sent.await, denied).await?.json()
    }
    pub(crate) async fn proof(&self, purpose: &str, request: Option<&str>) -> io::Result<Value> {
        let nonce = self.challenge(purpose).await?;
        self.sign(&nonce, request)
    }
    async fn challenge(&self, purpose: &str) -> io::Result<String> {
        let reply = self
            .post(
                "challenge",
                json!({"purpose":purpose}),
                if purpose == "worker" {
                    "The worker link is no longer available. Reconnect it with a fresh worker invitation."
                } else if purpose == "terminal" {
                    "On the host, run ox host devices, then ox host terminal <device> on."
                } else {
                    "This device needs to pair again. Run ox host pair on the host."
                },
                Duration::from_secs(12),
            )
            .await?;
        reply["nonce"]
            .as_str()
            .filter(|s| s.len() == 43)
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("Invalid device challenge"))
    }
    fn sign(&self, nonce: &str, request: Option<&str>) -> io::Result<Value> {
        let message = request.map_or_else(
            || nonce.to_owned(),
            |text| format!("{nonce}.{}", B64.encode(Sha256::digest(text.as_bytes()))),
        );
        Ok(json!({"nonce":nonce,"signature":self.key.sign(&message)?}))
    }
    /// Where this pairing's next settings nonces are held, shared by every
    /// client made from the same credential.
    fn nonce_key(&self) -> String {
        format!("{}\n{}", self.origin, self.local_pairing_id)
    }
    /// Forget the nonces held for this pairing, as when it is removed.
    pub fn forget_next_nonces(&self) {
        if let Some(held) = NEXT_NONCES_HELD.lock().unwrap().as_mut() {
            held.remove(&self.nonce_key());
        }
    }
    /// One signed settings request. It uses a nonce an earlier reply carried
    /// when one is held, and otherwise asks `/api/challenge` for one; `fresh`
    /// always asks. The reply's next nonce, from a host that gives one, is held
    /// for the next request.
    async fn settings_once(
        &self,
        path: &str,
        request: &str,
        timeout: Duration,
        fresh: bool,
    ) -> Result<Value, SettingsAttempt> {
        // Settled when the host answers; dropped before that, it keeps
        // counting what the host may still hold.
        let ticket = NonceTicket::new(self.nonce_key(), !fresh);
        let proof = match &ticket.nonce {
            Some(nonce) => self.sign(nonce, Some(request)),
            None => self.proof("settings", Some(request)).await,
        }
        .map_err(SettingsAttempt::Failed)?;
        let extra: &[(&str, &str)] = if ticket.asked {
            &[(NEXT_NONCE_HEADER, "1")]
        } else {
            &[]
        };
        let answer = send_with(
            &self.origin,
            path,
            Some(&self.cookie),
            &json!({"request":request,"proof":proof}),
            Some(timeout),
            None,
            extra,
        )
        .await
        .map_err(SettingsAttempt::Failed)?;
        // The host answered: it issues a next nonce only with a success, and
        // a refusal either spent the nonce or never held it.
        ticket.answered(
            answer
                .headers
                .get(NEXT_NONCE_HEADER)
                .and_then(|value| value.to_str().ok())
                .filter(|nonce| nonce.len() == 43)
                .map(str::to_owned),
        );
        if answer.status == reqwest::StatusCode::FORBIDDEN
            && answer.headers.contains_key(STALE_NONCE_HEADER)
        {
            return Err(SettingsAttempt::Stale);
        }
        status_result(answer.status, "The host refused this settings request.")
            .map_err(SettingsAttempt::Failed)?;
        answer.json().map_err(SettingsAttempt::Failed)
    }
    /// A terminal challenge: the spare one a prepared terminal left, while
    /// the host still holds it, or a new one.
    async fn terminal_challenge(&self) -> io::Result<(String, std::time::Instant)> {
        let spare = self
            .spare_terminal
            .lock()
            .unwrap()
            .take()
            .filter(|(_, issued)| issued.elapsed() < SPARE_CHALLENGE);
        match spare {
            Some(spare) => Ok(spare),
            None => {
                let issued = std::time::Instant::now();
                Ok((self.challenge("terminal").await?, issued))
            }
        }
    }
    pub async fn choose_project(
        &self,
        path: &std::path::Path,
        route: &ox_desk_core::runtime::Route,
    ) -> io::Result<std::path::PathBuf> {
        let reply = self
            .settings(json!({"action": "choose_project", "path": path, "route": route}))
            .await?;
        serde_json::from_value(reply["project"].clone()).map_err(io::Error::other)
    }

    /// Change the projects defined on the paired host: create, update (worker
    /// rules included), pin, delete or repair. The edit is signed for its exact
    /// text with this device's key, like every settings request, and the host
    /// applies it through the same `EditProject` path as a local client.
    /// `revision` is the `projects_revision` or reply `revision` last seen; the
    /// host refuses the edit with its sentence when the projects changed since.
    /// A refusal is an error carrying the host's sentence.
    pub async fn edit_project(
        &self,
        edit: &ox_desk_core::host_protocol::ProjectEdit,
        revision: Option<u64>,
    ) -> io::Result<ProjectEditReply> {
        let reply = self
            .settings(json!({"action": "edit_project", "edit": edit, "revision": revision}))
            .await?;
        serde_json::from_value(reply).map_err(io::Error::other)
    }

    pub async fn settings(&self, action: Value) -> io::Result<Value> {
        let timeout = match action["action"].as_str() {
            // The host gives provider catalog discovery 20 seconds.
            Some("test_provider" | "discover_provider_models" | "probe_provider") => {
                Duration::from_secs(25)
            }
            Some(
                "add_worker_link"
                | "add_worker_link_window"
                | "link_paired_host"
                | "remove_worker_link"
                | "pair_key_destination"
                | "review_key_transfer"
                | "send_key_transfer",
            ) => Duration::from_secs(75),
            _ => Duration::from_secs(12),
        };
        let path = "settings";
        let request = action.to_string();
        let _slot = self
            .settings_slots
            .acquire()
            .await
            .map_err(io::Error::other)?;
        let mut delay = Duration::from_millis(250);
        let mut fresh = false;
        let response = loop {
            match self.settings_once(path, &request, timeout, fresh).await {
                Ok(response) => break response,
                // The host did not hold the nonce, so it ran nothing. Sign
                // again once, over a nonce it has just issued.
                Err(SettingsAttempt::Stale) if !fresh => fresh = true,
                Err(SettingsAttempt::Stale) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "The host refused this settings request.",
                    ));
                }
                Err(SettingsAttempt::Failed(e))
                    if e.kind() == io::ErrorKind::WouldBlock && delay <= Duration::from_secs(2) =>
                {
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Err(SettingsAttempt::Failed(e)) => return Err(e),
            }
        };
        if let Some(message) = response["error"].as_str() {
            return Err(io::Error::other(message.to_owned()));
        }
        Ok(response)
    }
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(crate) async fn websocket(&self, path: &str, first: Value) -> io::Result<Socket> {
        self.websocket_with(path, async { Ok(first) }).await
    }
    /// Open a socket while its first message is still being made. The host
    /// reads that message after the upgrade, so a message that needs a round
    /// trip of its own, like a signed proof, costs the connection no extra one.
    pub(crate) async fn websocket_with(
        &self,
        path: &str,
        first: impl Future<Output = io::Result<Value>>,
    ) -> io::Result<Socket> {
        self.websocket_ready(path, first).await?.send().await
    }
    /// Open a socket and make its first message, without sending it yet:
    /// the caller decides later whether the socket is wanted.
    async fn websocket_ready(
        &self,
        path: &str,
        first: impl Future<Output = io::Result<Value>>,
    ) -> io::Result<ReadySocket> {
        let (connected, first) = tokio::join!(self.upgrade(path), first);
        let first = first?;
        let (socket, since) = connected?;
        Ok(ReadySocket {
            client: self.clone(),
            path: path.to_owned(),
            socket,
            since,
            first,
        })
    }
    /// Dial (or reuse the connection), open a stream and upgrade it.
    async fn upgrade(&self, path: &str) -> io::Result<(Socket, std::time::Instant)> {
        let authority = self.origin.trim_start_matches(crate::pairing::IROH_SCHEME);
        // A stream to a host key is already encrypted to that key, so the
        // socket on it is plain.
        let mut req = format!("ws://{authority}/api/{path}")
            .into_client_request()
            .map_err(io::Error::other)?;
        req.headers_mut().insert(
            header::ORIGIN,
            self.origin.parse().map_err(io::Error::other)?,
        );
        req.headers_mut()
            .insert(header::COOKIE, self.cookie.clone());
        use crate::stream_compression::{HEADER, ZSTD};
        if path == "socket" {
            req.headers_mut()
                .insert(HEADER, header::HeaderValue::from_static(ZSTD));
        }
        // The bridge sends each host frame as one text message. A project snapshot
        // can exceed tungstenite's default 16 MiB single-frame limit.
        let limit = if path == "socket" {
            LIMIT
        } else {
            MAX_OUTPUT_BYTES
        };
        let config = Some(
            WebSocketConfig::default()
                .max_frame_size(Some(limit))
                .max_message_size(Some(limit)),
        );
        #[cfg(any(test, feature = "fixture-transport"))]
        fixture_transport::register(&self.origin);
        let used = std::sync::atomic::AtomicUsize::new(0);
        let connect = async {
            let stream = crate::iroh_link::open(&self.origin).await?;
            used.store(stream.connection(), std::sync::atomic::Ordering::Relaxed);
            let (socket, response) =
                tokio_tungstenite::client_async_tls_with_config(req, stream, config, None).await?;
            let compressed = compressed_reply(response.headers());
            Ok::<_, WebSocketError>((socket, compressed, std::time::Instant::now()))
        };
        let connected = tokio::time::timeout(Duration::from_secs(12), connect).await;
        if !matches!(connected, Ok(Ok(_))) {
            crate::iroh_link::forget(
                &self.origin,
                used.load(std::sync::atomic::Ordering::Relaxed),
            );
        }
        let (socket, compressed, since) = connected?.map_err(websocket_error)?;
        // The session socket only reads a compressed stream.
        if path == "socket" && !compressed {
            return Err(io::Error::new(io::ErrorKind::Unsupported, UPDATE_HOST));
        }
        Ok((socket, since))
    }

    /// Dropping the input detaches from a host-owned session and ends a
    /// provider login, unless it was opened with [`PairedClient::keep_login`].
    pub async fn terminal(
        &self,
        request: OpenTerminal,
    ) -> io::Result<(flume::Sender<Input>, flume::Receiver<Event>)> {
        self.terminal_with_theme(request, None).await
    }

    pub async fn terminal_with_theme(
        &self,
        request: OpenTerminal,
        theme: Option<ClientTheme>,
    ) -> io::Result<(flume::Sender<Input>, flume::Receiver<Event>)> {
        self.terminal_with_offers(request, Offers::with_theme(theme))
            .await
    }

    async fn terminal_with_offers(
        &self,
        request: OpenTerminal,
        protocols: Offers,
    ) -> io::Result<(flume::Sender<Input>, flume::Receiver<Event>)> {
        let returning = protocols.keep_login && matches!(request, OpenTerminal::Attach { .. });
        let request = serde_json::to_string(&VersionedOpenTerminal { protocols, request })?;
        // The host reads the signed request after the upgrade (it waits five
        // seconds, as for the session socket), so the challenge round trip
        // overlaps the dial and the upgrade instead of preceding them.
        // Return the unused challenge if the task fails or is aborted before
        // the signed request is sent.
        let mut guard = SpareTerminalNonce::new(&self.spare_terminal);
        let ready = self
            .websocket_ready("operator", async {
                let (challenge, issued) = self.terminal_challenge().await?;
                let challenge = guard.store(challenge, issued);
                let proof = self.sign(challenge, Some(&request))?;
                Ok(json!({"proof":proof,"request":request}))
            })
            .await?;
        guard.disarm();
        let socket = ready.send().await?;
        Ok(terminal_channels_for(socket, returning))
    }

    pub async fn list_terminals(
        &self,
    ) -> io::Result<Vec<crate::terminal_protocol::TerminalSession>> {
        let (input, events) = self.terminal(OpenTerminal::List).await?;
        list_terminal_reply(input, events).await
    }

    pub async fn close_terminal(&self, session: String) -> io::Result<()> {
        let (_input, events) = self.terminal(OpenTerminal::Close { session }).await?;
        match terminal_reply(&events).await? {
            Event::Closed { closed: true } => Ok(()),
            _ => Err(io::Error::other("Invalid terminal close reply")),
        }
    }

    /// The same signed operator channel, as a typed session.
    ///
    /// It uses this client's TLS, cookie, origin and terminal proof, so the
    /// host's grant, review expiration and revocation are the ones
    /// [`PairedClient::terminal`] already has. Commands with a preview wait
    /// for [`Operator::run`].
    pub async fn operator(&self, request: OpenTerminal) -> io::Result<Operator> {
        self.operator_with_theme(request, None).await
    }

    pub async fn operator_with_theme(
        &self,
        request: OpenTerminal,
        theme: Option<ClientTheme>,
    ) -> io::Result<Operator> {
        let review = operator_review(&request);
        let (input, events) = self.terminal_with_theme(request, theme).await?;
        Ok(Operator::with_review(input, events, review))
    }

    /// Start a provider sign-in, or attach to one again, on a connection the
    /// sign-in may outlive. The host names it with [`Event::Login`]; attach
    /// with [`OpenTerminal::Attach`] and that ID. A host from before this
    /// sends no ID and ends the sign-in with the connection.
    ///
    /// An attachment that is lost before the host answers just ends. An
    /// [`Event::Error`] on one is the host's own refusal.
    pub async fn keep_login(&self, request: OpenTerminal) -> io::Result<Operator> {
        let review = operator_review(&request);
        let offers = Offers {
            keep_login: true,
            ..Offers::with_theme(None)
        };
        let (input, events) = self.terminal_with_offers(request, offers).await?;
        Ok(Operator::with_review(input, events, review))
    }

    /// Open the socket for an operator and sign its request, without sending
    /// the request: nothing starts on the host until [`PreparedTerminal::open`].
    /// A caller that may still decide against this terminal, like a screen
    /// that first lists the sessions it could attach to instead, overlaps
    /// those round trips with its own. A prepared terminal that is dropped
    /// keeps its challenge for the next terminal this client opens: the host
    /// allows a device only a few outstanding challenges.
    pub async fn prepare_terminal(
        &self,
        request: OpenTerminal,
        theme: Option<ClientTheme>,
    ) -> io::Result<PreparedTerminal> {
        let review = operator_review(&request);
        let request = serde_json::to_string(&VersionedOpenTerminal {
            protocols: Offers::with_theme(theme),
            request,
        })?;
        let mut guard = SpareTerminalNonce::new(&self.spare_terminal);
        let socket = self
            .websocket_ready("operator", async {
                let (challenge, issued) = self.terminal_challenge().await?;
                let challenge = guard.store(challenge, issued);
                let proof = self.sign(challenge, Some(&request))?;
                Ok(json!({"proof":proof,"request":request}))
            })
            .await?;
        Ok(PreparedTerminal {
            socket: Some(socket),
            review,
            request,
            spare: self.spare_terminal.clone(),
            nonce: guard.take(),
        })
    }

    /// Adapt the paired session socket for the shared host protocol reader.
    /// Dropping the desktop stream ends the task without affecting any runtime on the host.
    pub async fn session(&self) -> io::Result<UnixStream> {
        let socket = self
            .websocket_with("socket", self.proof("connect", None))
            .await?;
        let (desktop, bridge) = UnixStream::pair()?;
        bridge.set_nonblocking(true)?;
        let (input, output) = tokio::net::UnixStream::from_std(bridge)?.into_split();
        let (mut writer, reader) = socket.split();
        tokio::spawn(async move {
            let outgoing = forward_outgoing_session_frames(input, &mut writer);
            let incoming = receive_session(reader, output);
            tokio::select! { _ = outgoing => (), _ = incoming => () }
        });
        Ok(desktop)
    }
}

/// Buffered reader whose chunk buffer and consumed slices are volatile-zeroed
/// immediately and on drop, so `Client::SubmitSecret` plaintext never lingers
/// in an unzeroized `tokio::io::BufReader` or `Vec<u8>` line buffer.
struct ZeroizingLineReader<R> {
    inner: R,
    buf: ox_desk_core::asks::ZeroizingBytes,
    pos: usize,
    filled: usize,
}

impl<R: tokio::io::AsyncRead + Unpin> ZeroizingLineReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: ox_desk_core::asks::ZeroizingBytes(vec![0; 8192]),
            pos: 0,
            filled: 0,
        }
    }

    fn zeroize_slice(slice: &mut [u8]) {
        for byte in slice {
            // SAFETY: `byte` is a valid mutable reference inside our owned buffer.
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    fn append_zeroizing(out: &mut ox_desk_core::asks::ZeroizingBytes, chunk: &[u8]) {
        if out.0.capacity().saturating_sub(out.0.len()) < chunk.len() {
            let needed = out.0.len().saturating_add(chunk.len());
            let new_cap = needed.max(out.0.capacity().saturating_mul(2)).max(256);
            let mut grown = Vec::with_capacity(new_cap);
            grown.extend_from_slice(&out.0);
            Self::zeroize_slice(&mut out.0);
            out.0 = grown;
        }
        out.0.extend_from_slice(chunk);
    }

    /// Read the next newline-delimited frame into `out` (excluding `\n`).
    /// Returns `Ok(true)` for a complete frame within `limit`, or `Ok(false)`
    /// on clean EOF, truncated EOF, or a frame exceeding `limit`.
    async fn next_frame(
        &mut self,
        out: &mut ox_desk_core::asks::ZeroizingBytes,
        limit: usize,
    ) -> io::Result<bool> {
        out.clear_and_zeroize();
        loop {
            if self.pos >= self.filled {
                Self::zeroize_slice(&mut self.buf.0[..self.filled]);
                self.pos = 0;
                self.filled = 0;
                let n = self.inner.read(&mut self.buf.0).await?;
                if n == 0 {
                    out.clear_and_zeroize();
                    return Ok(false);
                }
                self.filled = n;
            }
            let remaining_budget = (limit + 1).saturating_sub(out.len());
            let available = &self.buf.0[self.pos..self.filled];
            let scan_len = available.len().min(remaining_budget);
            let window = &available[..scan_len];
            if let Some(nl_offset) = window.iter().position(|&b| b == b'\n') {
                Self::append_zeroizing(out, &window[..nl_offset]);
                let end = self.pos + nl_offset + 1;
                Self::zeroize_slice(&mut self.buf.0[self.pos..end]);
                self.pos = end;
                if out.len() > limit {
                    out.clear_and_zeroize();
                    return Ok(false);
                }
                return Ok(true);
            }
            Self::append_zeroizing(out, window);
            let end = self.pos + scan_len;
            Self::zeroize_slice(&mut self.buf.0[self.pos..end]);
            self.pos = end;
            if out.len() > limit {
                out.clear_and_zeroize();
                return Ok(false);
            }
        }
    }
}

impl<R> Drop for ZeroizingLineReader<R> {
    fn drop(&mut self) {
        self.buf.clear_and_zeroize();
    }
}

async fn forward_outgoing_session_frames(
    input: impl tokio::io::AsyncRead + Unpin,
    writer: &mut (impl futures_util::Sink<Message, Error = WebSocketError> + Unpin),
) -> io::Result<()> {
    let mut reader = ZeroizingLineReader::new(input);
    let mut line = ox_desk_core::asks::ZeroizingBytes::default();
    while reader.next_frame(&mut line, LIMIT).await? {
        let message = match std::str::from_utf8(&line) {
            Ok(text) => Message::text(text),
            Err(err) => {
                line.clear_and_zeroize();
                return Err(io::Error::other(err));
            }
        };
        line.clear_and_zeroize();
        writer.send(message).await.map_err(io::Error::other)?;
    }
    line.clear_and_zeroize();
    Ok(())
}

fn operator_review(request: &OpenTerminal) -> bool {
    !request.is_shell() && !matches!(request, OpenTerminal::Attach { .. })
}

/// An upgraded socket and the first message it is waiting for.
pub(crate) struct ReadySocket {
    client: PairedClient,
    path: String,
    socket: Socket,
    since: std::time::Instant,
    first: Value,
}
impl ReadySocket {
    async fn send(self) -> io::Result<Socket> {
        let mut socket = self.socket;
        // The host waits for the first message only so long. A message that
        // took longer to make, or a socket that waited longer to be wanted,
        // goes on a socket opened for it now.
        if self.since.elapsed() > FIRST_MESSAGE {
            socket = self.client.upgrade(&self.path).await?.0;
        }
        socket
            .send(Message::text(self.first.to_string()))
            .await
            .map_err(websocket_error)?;
        Ok(socket)
    }
}

/// Returns an unsent terminal challenge to `spare_terminal` if preparation
/// fails or its future is dropped/aborted before the challenge is consumed.
struct SpareTerminalNonce<'a> {
    spare: &'a std::sync::Mutex<Option<(String, std::time::Instant)>>,
    nonce: Option<(String, std::time::Instant)>,
}

impl<'a> SpareTerminalNonce<'a> {
    fn new(spare: &'a std::sync::Mutex<Option<(String, std::time::Instant)>>) -> Self {
        Self { spare, nonce: None }
    }

    fn store(&mut self, challenge: String, issued: std::time::Instant) -> &str {
        &self.nonce.insert((challenge, issued)).0
    }

    fn take(&mut self) -> Option<(String, std::time::Instant)> {
        self.nonce.take()
    }

    fn disarm(&mut self) {
        self.nonce = None;
    }
}

impl Drop for SpareTerminalNonce<'_> {
    fn drop(&mut self) {
        if let Some(nonce) = self.nonce.take() {
            *self.spare.lock().unwrap() = Some(nonce);
        }
    }
}

/// An operator whose socket is open and whose request is signed but not sent.
pub struct PreparedTerminal {
    socket: Option<ReadySocket>,
    review: bool,
    /// The signed request, to sign again when its challenge got old.
    request: String,
    spare: std::sync::Arc<std::sync::Mutex<Option<(String, std::time::Instant)>>>,
    nonce: Option<(String, std::time::Instant)>,
}
impl PreparedTerminal {
    /// Send the request: the host starts or attaches the terminal now.
    pub async fn open(mut self) -> io::Result<Operator> {
        let issued = self.nonce.take().map(|(_, issued)| issued);
        let mut socket = self
            .socket
            .take()
            .expect("a prepared terminal has its socket");
        // A challenge the host may forget before the request reaches it is
        // replaced: the host would close the socket without a word.
        if issued.is_none_or(|issued| issued.elapsed() >= SPARE_CHALLENGE) {
            let nonce = socket.client.challenge("terminal").await?;
            let proof = socket.client.sign(&nonce, Some(&self.request))?;
            socket.first = json!({"proof":proof,"request":self.request});
        }
        let (input, events) = terminal_channels(socket.send().await?);
        Ok(Operator::with_review(input, events, self.review))
    }
}
#[cfg(test)]
impl PreparedTerminal {
    /// Tests: make its challenge `by` older.
    pub(crate) fn age(&mut self, by: Duration) {
        if let Some((_, issued)) = &mut self.nonce {
            *issued -= by;
        }
    }
}
impl Drop for PreparedTerminal {
    /// Not opened: its challenge was never sent, so the next terminal uses it.
    fn drop(&mut self) {
        if let Some(nonce) = self.nonce.take() {
            *self.spare.lock().unwrap() = Some(nonce);
        }
    }
}

/// Whether the host's upgrade reply says it compresses the session socket.
/// A host from before compression does not answer the header.
fn compressed_reply(headers: &header::HeaderMap) -> bool {
    use crate::stream_compression::{HEADER, ZSTD};
    headers.get(HEADER).is_some_and(|v| v == ZSTD)
}

/// Each message is the next piece of the bridge's compressed stream, which
/// decodes to exactly what the shared reader takes. A message that does not
/// decode ends the session, so the reader sees the host disconnect.
async fn receive_session(
    mut reader: impl Stream<Item = Result<Message, WebSocketError>> + Unpin,
    mut output: impl tokio::io::AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut stream = crate::stream_compression::Decompressor::new()?;
    while let Some(msg) = reader.next().await {
        match msg.map_err(io::Error::other)? {
            Message::Binary(bytes) => {
                // One host frame, or one history block with its header.
                let frame = stream.message(&bytes, LIMIT + 1)?;
                output.write_all(&frame).await?;
            }
            Message::Ping(_) | Message::Pong(_) => (),
            _ => break,
        }
    }
    Ok::<(), io::Error>(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::history_stream;

    #[test]
    fn requests_at_once_never_ask_for_more_next_nonces_than_the_limit() {
        let key = "https://nonce-test.invalid\nconcurrent".to_owned();
        let tickets: Vec<NonceTicket> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| NonceTicket::new(key.clone(), true)))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(tickets.iter().filter(|t| t.asked).count(), NEXT_NONCES);
        // Requests the host answered without a nonce free their place.
        for ticket in tickets {
            ticket.answered(None);
        }
        let (a, b, c) = (
            NonceTicket::new(key.clone(), true),
            NonceTicket::new(key.clone(), true),
            NonceTicket::new(key.clone(), true),
        );
        assert!(a.asked && b.asked && !c.asked);
        a.answered(Some("a".repeat(43)));
        // A request that never heard back keeps its place: the host may hold
        // the nonce it issued for it.
        drop(b);
        c.answered(None);
        let d = NonceTicket::new(key.clone(), true);
        assert_eq!(d.nonce.as_deref(), Some("a".repeat(43).as_str()));
        // The lost request's place and this one's ask fill the two places.
        assert!(d.asked);
        assert!(!NonceTicket::new(key.clone(), false).asked);
        d.answered(None);
    }

    #[test]
    fn a_next_nonce_is_used_for_45_seconds_and_counted_until_the_host_drops_it() {
        let start = Instant::now();
        let mut book = NonceBook::default();
        assert!(book.ask(start) && book.ask(start) && !book.ask(start));
        book.answered(true, Some("old".into()), start);
        book.answered(true, Some("new".into()), start + Duration::from_secs(10));
        assert_eq!(
            book.take(start + Duration::from_secs(20)),
            Some(("new".into(), start + Duration::from_secs(10)))
        );
        // Too old to send, but the host still holds it: it takes a place.
        let late = start + Duration::from_secs(50);
        assert_eq!(book.take(late), None);
        assert!(book.ask(late) && !book.ask(late));
        book.answered(true, None, late);
        let gone = start + Duration::from_secs(61);
        assert_eq!(book.take(gone), None);
        assert!(book.held.is_empty());
    }

    #[test]
    fn nonces_a_lost_request_may_have_left_on_the_host_count_until_they_expire() {
        let start = Instant::now();
        let mut book = NonceBook::default();
        book.held.push((Some("spent".into()), start));
        let (_, issued) = book.take(start + Duration::from_secs(5)).unwrap();
        let sent = start + Duration::from_secs(5);
        assert!(book.ask(sent));
        // The reply never came: the spent nonce may never have arrived, and a
        // next nonce may have been issued. Neither can be used; both count.
        book.lost(true, Some(issued), sent);
        assert_eq!(book.take(sent), None);
        assert!(!book.ask(sent));
        // The spent one goes when the host would have dropped it...
        let later = start + Duration::from_secs(61);
        assert!(book.ask(later) && !book.ask(later));
        book.answered(true, None, later);
        // ...and the possible next nonce 60 seconds after the request.
        assert_eq!(book.held.len(), 1);
        book.expire(sent + HOST_NONCE_LIFE);
        assert!(book.held.is_empty());
    }

    fn compressed_messages(parts: &[&[u8]]) -> Vec<Result<Message, WebSocketError>> {
        let mut stream = crate::stream_compression::Compressor::new().unwrap();
        parts
            .iter()
            .map(|part| Ok(Message::Binary(stream.message(part).unwrap().into())))
            .collect()
    }

    fn history_block(first: bool, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if first {
            out.push(history_stream::MARKER);
        }
        out.extend((bytes.len() as u32).to_be_bytes());
        out.extend(bytes);
        out
    }

    #[tokio::test]
    async fn a_compressed_session_carries_frames_and_history_blocks() {
        use ox_desk_core::host_protocol::{Server, read_frame};
        let mut snapshot =
            br#"{"type":"snapshot","cursor":{"epoch":"boot","seq":3},"scopes":[]}"#.to_vec();
        snapshot.resize(history_stream::BLOCK_BYTES + 10, b' ');
        let (first, rest) = snapshot.split_at(history_stream::BLOCK_BYTES);
        let messages = compressed_messages(&[
            b"{\"type\":\"ack\",\"id\":\"one\"}\n",
            &history_block(true, first),
            &history_block(false, rest),
            b"{\"type\":\"ack\",\"id\":\"two\"}\n",
        ]);
        let mut wire = Vec::new();
        receive_session(futures_util::stream::iter(messages), &mut wire)
            .await
            .unwrap();
        let mut input = wire.as_slice();
        assert!(matches!(read_frame(&mut input).unwrap(), Server::Ack { id } if id == "one"));
        assert!(
            matches!(read_frame(&mut input).unwrap(), Server::Snapshot { cursor, .. } if cursor.seq == 3)
        );
        assert!(matches!(read_frame(&mut input).unwrap(), Server::Ack { id } if id == "two"));
        assert!(input.is_empty());
    }

    #[tokio::test]
    async fn a_cut_or_damaged_session_message_is_an_error_and_ends_the_stream() {
        let ack = b"{\"type\":\"ack\",\"id\":\"one\"}\n";
        let mut messages = compressed_messages(&[ack, ack]);
        let Ok(Message::Binary(second)) = messages.pop().unwrap() else {
            unreachable!()
        };
        for damaged in [
            second.slice(..second.len() - 1),
            tokio_tungstenite::tungstenite::Bytes::from_static(&[0x55; 16]),
        ] {
            let mut stream = messages
                .iter()
                .map(|m| Ok(m.as_ref().unwrap().clone()))
                .collect::<Vec<_>>();
            stream.push(Ok(Message::Binary(damaged)));
            let mut wire = Vec::new();
            assert!(
                receive_session(futures_util::stream::iter(stream), &mut wire)
                    .await
                    .is_err()
            );
            assert_eq!(wire, ack);
        }
    }

    #[tokio::test]
    async fn an_uncompressed_text_frame_ends_the_session() {
        let messages =
            futures_util::stream::iter([Ok(Message::text(r#"{"type":"ack","id":"next"}"#))]);
        let mut wire = Vec::new();
        receive_session(messages, &mut wire).await.unwrap();
        assert!(ox_desk_core::host_protocol::read_frame(&mut wire.as_slice()).is_err());
    }

    #[test]
    fn a_host_that_does_not_answer_the_compression_header_is_refused() {
        use crate::stream_compression::{HEADER, ZSTD};
        let mut headers = header::HeaderMap::new();
        assert!(!compressed_reply(&headers));
        headers.insert(HEADER, header::HeaderValue::from_static("gzip"));
        assert!(!compressed_reply(&headers));
        headers.insert(HEADER, header::HeaderValue::from_static(ZSTD));
        assert!(compressed_reply(&headers));
    }

    #[test]
    fn websocket_preserves_transport_errors_for_reconnecting_readers() {
        let reset = WebSocketError::Io(io::ErrorKind::ConnectionReset.into());
        assert_eq!(
            websocket_error(reset).kind(),
            io::ErrorKind::ConnectionReset
        );
        let refused = WebSocketError::Http(Box::new(
            tokio_tungstenite::tungstenite::http::Response::builder()
                .status(403)
                .body(None)
                .unwrap(),
        ));
        assert_eq!(websocket_error(refused).kind(), io::ErrorKind::Other);
    }

    fn credential(key: &str, token: &str) -> Credential {
        serde_json::from_value(json!({
            "origin": format!("iroh://{}", "ab".repeat(32)),
            "key": { "Software": key },
            "token": token,
        }))
        .unwrap()
    }

    #[test]
    fn local_corruption_classifies_only_local_key_and_cookie_defects() {
        // One is a valid P-256 scalar; the value itself is synthetic.
        let valid_key = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
        assert_eq!(
            credential(valid_key, "synthetic-token").local_corruption(),
            None
        );
        assert_eq!(
            credential("not-a-signing-key", "synthetic-token").local_corruption(),
            Some(LocalCorruption::SigningKey)
        );
        assert_eq!(
            credential(valid_key, "synthetic\ncookie").local_corruption(),
            Some(LocalCorruption::Cookie)
        );
    }

    #[test]
    fn conflict_is_reported_as_a_stale_snapshot() {
        let error = status_result(reqwest::StatusCode::CONFLICT, "denied").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn forbidden_keeps_the_callers_denied_message() {
        let error = status_result(reqwest::StatusCode::FORBIDDEN, "pair again").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "pair again");
    }

    #[test]
    fn pairing_keeps_the_canonical_origin_and_detects_a_branded_invitation() {
        let origin = format!("iroh://{}", "ab".repeat(32));
        let code = "Z".repeat(43);
        let legacy = format!("{origin}/#pair={code}");
        let branded = crate::pairing::branded_origin(&legacy);
        assert!(Invitation::is_qr_payload(&legacy));
        assert!(Invitation::is_qr_payload(&branded));

        let legacy = Invitation::parse(&legacy, "").unwrap();
        let branded = Invitation::parse(&branded, "").unwrap();
        assert_eq!(legacy.origin, origin);
        assert_eq!(branded.origin, origin);
        assert_eq!(legacy.brand, None);
        assert_eq!(branded.brand, Some(crate::pairing::RelayBrand::Ox));
        let oxe = crate::pairing::RelayBrand::Oxe.share_origin(&format!("{origin}/#pair={code}"));
        assert!(Invitation::is_qr_payload(&oxe));
        let oxe = Invitation::parse(&oxe, "").unwrap();
        assert_eq!(oxe.origin, origin);
        assert_eq!(oxe.brand, Some(crate::pairing::RelayBrand::Oxe));
    }

    #[test]
    fn an_invitation_is_a_host_key_with_a_code_or_a_link() {
        let origin = format!("iroh://{}", "ab".repeat(32));
        for address in [origin.clone(), format!("{origin}/"), format!(" {origin} ")] {
            assert_eq!(
                Invitation::parse(&address, "0123-4567-89AB")
                    .unwrap()
                    .origin,
                origin
            );
        }
        let link = format!("{origin}/#pair={}", "a".repeat(43));
        assert_eq!(Invitation::parse(&link, "").unwrap().origin, origin);
        assert!(Invitation::is_qr_payload(&link));
        // A Tailscale Serve address no longer names an OX host.
        for address in [
            "build.tail.ts.net".to_owned(),
            format!("https://build.tail.ts.net/#pair={}", "a".repeat(43)),
        ] {
            assert!(Invitation::parse(&address, "0123-4567-89AB").is_err());
            assert!(!Invitation::is_qr_payload(&address));
        }
    }

    #[test]
    fn a_pairing_request_names_its_role_and_falls_back_to_the_older_class() {
        let mut device = asked("phone", None);
        assert_eq!(device, json!({"role": "device", "kind": "phone"}));
        device["code"] = json!("c");
        legacy_asked(&mut device);
        assert_eq!(device, json!({"class": "phone", "code": "c"}));
        let mut worker = asked("desktop", Some("source-host"));
        assert_eq!(worker, json!({"role": "worker", "source": "source-host"}));
        legacy_asked(&mut worker);
        assert_eq!(worker, json!({"class": "host", "source": "source-host"}));
    }

    #[test]
    fn a_pairing_identity_is_stable_opaque_and_not_shared_with_another_pairing() {
        let credential = |token: &str| Credential {
            origin: format!("iroh://{}", "ab".repeat(32)),
            key: SavedKey::Software(B64.encode([0u8; 32])),
            token: token.into(),
            grants: None,
            host_name: None,
        };
        let first = credential("secret-token-a");
        let second = credential("secret-token-b");
        assert_eq!(first.identity(), first.identity());
        assert_eq!(first.identity().len(), 32);
        assert!(!first.identity().contains("secret-token"));
        assert_ne!(first.identity(), second.identity());
    }
}

#[cfg(any(test, feature = "fixture-transport"))]
mod fixture_transport;
#[cfg(feature = "fixture-transport")]
pub use fixture_transport::{enable as enable_fixture_transport, know_simulator_host};
#[cfg(test)]
mod fixture;

async fn terminal_reply(events: &flume::Receiver<Event>) -> io::Result<Event> {
    match tokio::time::timeout(Duration::from_secs(8), events.recv_async()).await? {
        Ok(Event::Error { error }) => Err(io::Error::other(error)),
        Ok(event) => Ok(event),
        Err(_) => Err(io::Error::other("The host disconnected")),
    }
}

pub async fn list_terminal_reply(
    _input: flume::Sender<Input>,
    events: flume::Receiver<Event>,
) -> io::Result<Vec<crate::terminal_protocol::TerminalSession>> {
    match terminal_reply(&events).await? {
        Event::Sessions { sessions } => Ok(sessions),
        _ => Err(io::Error::other("Invalid terminal list reply")),
    }
}

/// Same-user terminal API on the host's private admin socket.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub async fn local_terminal(
    state_dir: &std::path::Path,
    request: OpenTerminal,
) -> io::Result<(flume::Sender<Input>, flume::Receiver<Event>)> {
    local_terminal_with_theme(state_dir, request, None).await
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub async fn local_terminal_with_theme(
    state_dir: &std::path::Path,
    request: OpenTerminal,
    theme: Option<ClientTheme>,
) -> io::Result<(flume::Sender<Input>, flume::Receiver<Event>)> {
    let request = serde_json::to_string(&VersionedOpenTerminal {
        protocols: Offers::with_theme(theme),
        request,
    })?;
    let path = crate::admin::socket_path(state_dir);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut conn = loop {
        match tokio::net::UnixStream::connect(&path).await {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            result => break result?,
        }
    };
    if conn.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Invalid host peer",
        ));
    }
    let mut open = serde_json::to_vec(&crate::admin::Request::Terminal { request })?;
    open.push(b'\n');
    conn.write_all(&open).await?;
    let socket = WebSocketStream::from_raw_socket(
        conn,
        tokio_tungstenite::tungstenite::protocol::Role::Client,
        Some(
            WebSocketConfig::default()
                .max_frame_size(Some(MAX_OUTPUT_BYTES))
                .max_message_size(Some(MAX_OUTPUT_BYTES)),
        ),
    )
    .await;
    Ok(terminal_channels(socket))
}

pub(crate) fn terminal_channels<S>(
    socket: WebSocketStream<S>,
) -> (flume::Sender<Input>, flume::Receiver<Event>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    terminal_channels_for(socket, false)
}

/// `returning` is a client that attaches to its own sign-in again and retries
/// until it is back. A socket that closes before the host answered is one more
/// lost connection to it, so it gets no error that reads like a refusal.
pub(crate) fn terminal_channels_for<S>(
    socket: WebSocketStream<S>,
    returning: bool,
) -> (flume::Sender<Input>, flume::Receiver<Event>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (keys, input) = flume::bounded::<Input>(64);
    let (updates, events) = flume::bounded(8);
    // Recovery does not enqueue behind user input or keep its owner alive.
    let (resync, recovery) = flume::bounded(1);
    let (mut out, mut incoming) = socket.split();
    tokio::spawn(async move {
        let scrolls_to_bottom = std::sync::atomic::AtomicBool::new(false);
        let replaces_text = std::sync::atomic::AtomicBool::new(false);
        let refusals = updates.clone();
        let send = async {
            loop {
                let frame = tokio::select! {
                    biased;
                    request = recovery.recv_async() => {
                        if request.is_err() { break; }
                        Input::Resync
                    }
                    frame = input.recv_async() => {
                        let Ok(frame) = frame else { break; };
                        frame
                    }
                };
                if let Input::ScrollToBottom { scrolled_rows } = frame
                    && !scrolls_to_bottom.load(std::sync::atomic::Ordering::Relaxed)
                {
                    for step in crate::terminal_protocol::scroll_steps(scrolled_rows) {
                        out.send(Message::text(serde_json::to_string(&step)?))
                            .await
                            .map_err(io::Error::other)?;
                    }
                    continue;
                }
                // An older host closes the connection on this frame, so it gets
                // what a refusal leaves: the suffix alone.
                if let Input::Replace { id, suffix, .. } = &frame
                    && !replaces_text.load(std::sync::atomic::Ordering::Relaxed)
                {
                    if !suffix.is_empty() {
                        let suffix = Input::Keys {
                            text: suffix.clone(),
                        };
                        out.send(Message::text(serde_json::to_string(&suffix)?))
                            .await
                            .map_err(io::Error::other)?;
                    }
                    let notice = TerminalNotice::Replaced {
                        id: *id,
                        outcome: ReplaceOutcome::Refused {
                            reason: "unsupported".into(),
                        },
                    };
                    if refusals.send_async(Event::Notice { notice }).await.is_err() {
                        break;
                    }
                    continue;
                }
                if let Input::Paste { text } = &frame
                    && !frame.fits_frame()
                {
                    for chunk in crate::terminal_protocol::paste_chunks(text) {
                        out.send(Message::text(serde_json::to_string(&chunk)?))
                            .await
                            .map_err(io::Error::other)?;
                    }
                    continue;
                }
                out.send(Message::text(serde_json::to_string(&frame)?))
                    .await
                    .map_err(io::Error::other)?;
            }
            Ok::<(), io::Error>(())
        };
        let receive = async {
            let mut started = false;
            let mut selected = false;
            let mut viewport = operator::RemoteViewport::default();
            let mut scrolled_back = None;
            let mut stream = crate::stream_compression::Decompressor::new()?;
            while let Some(frame) = incoming.next().await {
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(_) if !started => break,
                    Err(error) => return Err(io::Error::other(error)),
                };
                let event = match frame {
                    Message::Text(text) => {
                        let Ok(control) = serde_json::from_str::<Control>(&text) else {
                            break;
                        };
                        match control {
                            Control::Selected {
                                version,
                                capability,
                                features,
                            } if !selected
                                && TERMINAL_PROTOCOLS.iter().any(|protocol| {
                                    protocol.version == version && protocol.capability == capability
                                }) =>
                            {
                                selected = true;
                                let names = |name| features.iter().any(|feature| feature == name);
                                let named = names(crate::terminal_protocol::SCROLL_TO_BOTTOM);
                                replaces_text.store(
                                    names(crate::terminal_protocol::REPLACE_TEXT),
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                                scrolls_to_bottom
                                    .store(named, std::sync::atomic::Ordering::Relaxed);
                                scrolled_back = named.then_some(false);
                                continue;
                            }
                            Control::Error { error } => Event::Error { error },
                            _ if !selected => break,
                            Control::Review {
                                review,
                                cwd,
                                cancels_turn,
                            } => Event::Review {
                                review,
                                cwd,
                                cancels_turn,
                            },
                            Control::Running { running } => Event::Running { running },
                            Control::Exit { exit } => Event::Exit { exit },
                            Control::Session { session } => Event::Session { session },
                            Control::Sessions { sessions } => Event::Sessions { sessions },
                            Control::Notice { notice } => Event::Notice { notice },
                            Control::Closed { closed } => Event::Closed { closed },
                            Control::ScrolledBack {
                                scrolled_back: scrolled,
                            } => {
                                scrolled_back = Some(scrolled);
                                continue;
                            }
                            Control::Login { login } => Event::Login { login },
                            Control::Unknown => Event::Unknown(serde::de::IgnoredAny),
                            Control::Selected { .. } => break,
                        }
                    }
                    Message::Binary(bytes) if selected && started => {
                        let bytes = stream.message(&bytes, MAX_OUTPUT_BYTES)?;
                        let Some(frame) = WireViewport::decode(&bytes) else {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Invalid terminal viewport",
                            ));
                        };
                        match viewport.apply(frame) {
                            operator::ViewportAction::Show(viewport) => {
                                Event::Viewport(crate::terminal_protocol::Viewport {
                                    scrolled_back,
                                    replaces_text: replaces_text
                                        .load(std::sync::atomic::Ordering::Relaxed),
                                    ..viewport
                                })
                            }
                            operator::ViewportAction::Resync => {
                                resync.send_async(()).await.map_err(io::Error::other)?;
                                continue;
                            }
                            operator::ViewportAction::Wait => continue,
                        }
                    }
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => break,
                };
                started |= matches!(
                    event,
                    Event::Review { .. }
                        | Event::Running { .. }
                        | Event::Error { .. }
                        | Event::Sessions { .. }
                        | Event::Closed { .. }
                );
                updates.send_async(event).await.map_err(io::Error::other)?;
            }
            if !started && !returning {
                let _ = updates
                    .send_async(Event::Error {
                        error: "The host closed the terminal before startup. Check that OX on the host and this device are both up to date.".into(),
                    })
                    .await;
            }
            Ok::<(), io::Error>(())
        };
        tokio::select! {_=send=>(),_=receive=>()}
    });
    (keys, events)
}

#[cfg(test)]
mod live_end_tests {
    use super::*;
    use crate::terminal_protocol::MAX_ROWS;
    use tokio_tungstenite::tungstenite::protocol::Role;

    /// What a host receives when the client asks for the live end, after
    /// answering with `selected`.
    async fn frames(selected: serde_json::Value, count: usize) -> Vec<serde_json::Value> {
        let (client, host) = tokio::io::duplex(4096);
        let mut host = WebSocketStream::from_raw_socket(host, Role::Server, None).await;
        let (input, events) =
            terminal_channels(WebSocketStream::from_raw_socket(client, Role::Client, None).await);
        for frame in [
            selected,
            serde_json::json!({"type": "running", "running": true}),
        ] {
            host.send(Message::text(frame.to_string())).await.unwrap();
        }
        // The client has read the answer once the next event is out.
        events.recv_async().await.unwrap();
        input
            .send_async(Input::ScrollToBottom {
                scrolled_rows: u32::from(MAX_ROWS) + 5,
            })
            .await
            .unwrap();
        let mut frames = Vec::new();
        while frames.len() < count {
            let Message::Text(text) = host.next().await.unwrap().unwrap() else {
                continue;
            };
            frames.push(serde_json::from_str(&text).unwrap());
        }
        frames
    }

    #[tokio::test]
    async fn only_a_host_that_names_the_feature_gets_the_new_frame() {
        let protocol = TERMINAL_PROTOCOLS[0];
        let old = serde_json::json!({
            "type": "selected",
            "version": protocol.version,
            "capability": protocol.capability,
        });
        let steps = frames(old.clone(), 2).await;
        let rows: i64 = steps
            .iter()
            .map(|step| {
                assert_eq!(step["type"], "scroll", "{step}");
                step["rows"].as_i64().unwrap()
            })
            .sum();
        assert_eq!(rows, i64::from(MAX_ROWS) + 5);

        let mut new = old;
        new["features"] = serde_json::json!(["scroll-to-bottom", "something-newer"]);
        assert_eq!(
            frames(new, 1).await,
            [serde_json::json!({"type": "scroll_to_bottom"})]
        );
    }

    #[tokio::test]
    async fn a_host_without_the_feature_gets_the_suffix_and_never_a_replacement() {
        let protocol = TERMINAL_PROTOCOLS[0];
        let replace = |id, suffix: &str| Input::Replace {
            id,
            old: "teh".into(),
            new: "the".into(),
            suffix: suffix.into(),
        };
        for features in [vec![], vec!["scroll-to-bottom", "replace-text"]] {
            let named = !features.is_empty();
            let (client, host) = tokio::io::duplex(4096);
            let mut host = WebSocketStream::from_raw_socket(host, Role::Server, None).await;
            let (input, events) = terminal_channels(
                WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            );
            let mut selected = serde_json::json!({
                "type": "selected",
                "version": protocol.version,
                "capability": protocol.capability,
            });
            if named {
                selected["features"] = serde_json::json!(features);
            }
            for frame in [
                selected,
                serde_json::json!({"type": "running", "running": true}),
            ] {
                host.send(Message::text(frame.to_string())).await.unwrap();
            }
            events.recv_async().await.unwrap();
            for frame in [
                replace(1, " "),
                replace(2, ""),
                Input::Keys { text: "x".into() },
            ] {
                input.send_async(frame).await.unwrap();
            }
            let mut received = Vec::new();
            while received.last() != Some(&serde_json::json!({"type": "keys", "text": "x"})) {
                if let Message::Text(text) = host.next().await.unwrap().unwrap() {
                    received.push(serde_json::from_str(&text).unwrap());
                }
            }
            if named {
                assert_eq!(received.len(), 3);
                assert_eq!(received[0]["type"], "replace");
                continue;
            }
            let space = serde_json::json!({"type": "keys", "text": " "});
            assert_eq!(received[..received.len() - 1], [space]);
            for expected in [1, 2] {
                let Event::Notice {
                    notice: TerminalNotice::Replaced { id, outcome },
                } = events.recv_async().await.unwrap()
                else {
                    panic!("expected the answer");
                };
                assert_eq!(id, expected);
                assert!(matches!(outcome, ReplaceOutcome::Refused { .. }));
            }
        }
    }

    /// Where each viewport says it is, and whether the host replaces text, from
    /// a host that answers with `features` and then scrolls away from the live
    /// end.
    async fn positions(features: &[&str], scrolls: bool) -> Vec<(Option<bool>, bool)> {
        use crate::terminal_protocol::{MIN_COLS, MIN_ROWS, WireViewport};
        use ox_terminal_grid::{Cell, Grid, Row, ViewportUpdate};

        let (client, host) = tokio::io::duplex(1 << 16);
        let mut host = WebSocketStream::from_raw_socket(host, Role::Server, None).await;
        let (_input, events) =
            terminal_channels(WebSocketStream::from_raw_socket(client, Role::Client, None).await);
        let protocol = TERMINAL_PROTOCOLS[0];
        let mut stream = crate::stream_compression::Compressor::new().unwrap();
        for frame in [
            serde_json::json!({
                "type": "selected", "version": protocol.version,
                "capability": protocol.capability, "features": features,
            }),
            serde_json::json!({"type": "running", "running": true}),
        ] {
            host.send(Message::text(frame.to_string())).await.unwrap();
        }
        for sequence in 1..=2 {
            if sequence == 2 && scrolls {
                let moved = serde_json::json!({"type": "scrolled_back", "scrolled_back": true});
                host.send(Message::text(moved.to_string())).await.unwrap();
            }
            let row = Row {
                cells: vec![Cell::default(); MIN_COLS.into()],
                ..Row::default()
            };
            let frame = WireViewport {
                sequence,
                update: ViewportUpdate::Full(Grid {
                    size: (MIN_ROWS, MIN_COLS),
                    rows: vec![row; MIN_ROWS.into()],
                    ..Grid::default()
                }),
                echo: None,
                login_url: None,
            };
            let frame = stream.message(&frame.encode()).unwrap();
            host.send(Message::Binary(frame.into())).await.unwrap();
        }
        let mut positions = Vec::new();
        while positions.len() < 2 {
            if let Event::Viewport(viewport) = events.recv_async().await.unwrap() {
                positions.push((viewport.scrolled_back, viewport.replaces_text));
            }
        }
        positions
    }

    #[tokio::test]
    async fn a_viewport_says_where_it_is_when_the_host_does() {
        let new = positions(&["scroll-to-bottom"], true).await;
        assert_eq!(new, [(Some(false), false), (Some(true), false)]);
        assert_eq!(positions(&[], false).await, [(None, false); 2]);
        assert_eq!(positions(&["replace-text"], false).await, [(None, true); 2]);
    }
}

#[cfg(test)]
mod spare_nonce_tests {
    use super::SpareTerminalNonce;
    use std::sync::Mutex;
    use std::time::Instant;

    #[test]
    fn spare_terminal_nonce_returns_challenge_on_drop_unless_taken_or_disarmed() {
        let spare = Mutex::new(None);
        {
            let mut guard = SpareTerminalNonce::new(&spare);
            let stored = guard.store("nonce-cancelled".into(), Instant::now());
            assert_eq!(stored, "nonce-cancelled");
        }
        assert_eq!(
            spare.lock().unwrap().as_ref().map(|(c, _)| c.as_str()),
            Some("nonce-cancelled")
        );

        *spare.lock().unwrap() = None;
        {
            let mut guard = SpareTerminalNonce::new(&spare);
            guard.store("nonce-taken".into(), Instant::now());
            let taken = guard.take();
            assert_eq!(taken.as_ref().map(|(c, _)| c.as_str()), Some("nonce-taken"));
        }
        assert!(spare.lock().unwrap().is_none());

        {
            let mut guard = SpareTerminalNonce::new(&spare);
            guard.store("nonce-sent".into(), Instant::now());
            guard.disarm();
        }
        assert!(spare.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn zeroizing_outgoing_session_reader_forwards_submit_secret_frames_and_scrubs_buffers() {
        use ox_desk_core::{
            asks::{SecretString, ZeroizingBytes},
            host_protocol::{Client, Scope},
            runtime::{RequestId, Route},
        };

        let secret_frame = Client::SubmitSecret {
            id: "req-sec-42".into(),
            scope: Scope {
                project: "/work/repo".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            request: RequestId::Text("ask-sec-42".into()),
            approval: "approval-tok".into(),
            secret: SecretString::new("top-secret-paired-wire-value-12345"),
        };
        let hello_frame = Client::Hello { version: 1 };

        let mut raw_stream = ZeroizingBytes::default();
        raw_stream
            .0
            .extend_from_slice(&serde_json::to_vec(&hello_frame).unwrap());
        raw_stream.0.push(b'\n');
        raw_stream
            .0
            .extend_from_slice(&serde_json::to_vec(&secret_frame).unwrap());
        raw_stream.0.push(b'\n');

        let mut reader =
            super::ZeroizingLineReader::new(std::io::Cursor::new(raw_stream.0.clone()));
        let mut line = ZeroizingBytes::default();

        assert!(reader.next_frame(&mut line, super::LIMIT).await.unwrap());
        let first: Client = serde_json::from_slice(&line).unwrap();
        assert!(matches!(first, Client::Hello { version: 1 }));

        assert!(reader.next_frame(&mut line, super::LIMIT).await.unwrap());
        let second: Client = serde_json::from_slice(&line).unwrap();
        match second {
            Client::SubmitSecret { id, secret, .. } => {
                assert_eq!(id, "req-sec-42");
                assert_eq!(secret.as_str(), "top-secret-paired-wire-value-12345");
            }
            other => panic!("unexpected second frame: {other:?}"),
        }
        // Consumed bytes in the reader chunk buffer are already volatile-zeroed!
        assert!(
            reader.buf.0[..reader.pos].iter().all(|&b| b == 0),
            "consumed chunk bytes in ZeroizingLineReader must be zeroed immediately"
        );

        // Clean EOF scrubs `line` too.
        assert!(!reader.next_frame(&mut line, super::LIMIT).await.unwrap());
        assert!(line.is_empty());
        let line_cap_slice =
            unsafe { std::slice::from_raw_parts(line.0.as_ptr(), line.0.capacity()) };
        assert!(
            line_cap_slice.iter().all(|&b| b == 0),
            "ZeroizingBytes backing capacity must be completely zeroed"
        );
        raw_stream.clear_and_zeroize();
    }
}
