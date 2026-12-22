//! The iroh relay a host uses, and the gate that admits endpoints to it.
//!
//! A host chooses one of three (`ox host relay use`, or Settings):
//!
//! - **The OX relay in Helsinki** (the default). The host asks the OX gate
//!   whether its key is admitted: a phone running OX vouches for the hosts it
//!   uses, and an admitted host vouches for its own peers. While it is
//!   admitted, the key listener makes the OX relay its home and vouches with
//!   its own key for the keys of its paired devices, the key it dials linked
//!   hosts with and the worker hosts it links to. Until then, and once the
//!   relay has been out of reach for a minute, it uses iroh's public relays.
//! - **iroh's public relays**. No traffic to any gate.
//! - **Your own relay** (`ox host relay set`). The host vouches with the
//!   relay operator's token for its own keys and the keys of everything paired
//!   with it, every day and whenever a new one appears.
//!
//! With the OX relay or your own, the listener publishes the gate's origin in
//! its address record, so a device that pairs can admit itself there.
//!
//! The choice is stored in `relay.json` in the host state directory, mode
//! 0600. An operator token is never printed, logged or sent anywhere but the
//! gate.
use serde::{Deserialize, Serialize};

/// The OX relay and the gate that admits to it.
pub const OX_RELAY: &str = "https://relay-hel1.oxstack.eu";
pub const OX_GATE: &str = "https://gate.oxstack.eu";

/// The gate to use for relay `url` when none is named. Only the OX relay has
/// one; any other relay needs `--gate`.
pub fn default_gate(url: &str) -> Option<&'static str> {
    (origin(url).as_deref() == Some(OX_RELAY)).then_some(OX_GATE)
}

/// `https://<DNS name>[:port]` with nothing after it, without a trailing
/// slash. Both the relay and the gate are given this way.
pub fn origin(input: &str) -> Option<String> {
    let url = url::Url::parse(input.trim()).ok()?;
    let plain = url.scheme() == "https"
        && matches!(url.host(), Some(url::Host::Domain(_)))
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    plain.then(|| url.as_str().trim_end_matches('/').to_owned())
}

/// Which relay a host uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// The OX relay in Helsinki, while the host is admitted to it.
    #[default]
    Ox,
    /// iroh's public relays.
    Public,
    /// The relay set with `ox host relay set`, with its operator token.
    Own,
}

impl Choice {
    pub const ALL: [Choice; 3] = [Choice::Ox, Choice::Public, Choice::Own];

    pub fn label(self) -> &'static str {
        match self {
            Choice::Ox => "OX relay in Helsinki",
            Choice::Public => "Public relays",
            Choice::Own => "Own relay",
        }
    }
}

/// What admitted a key at the gate. A newer gate may name another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A phone running OX vouched with App Attest.
    Phone,
    /// The relay's operator vouched with the operator token.
    Operator,
    /// Another admitted OX host vouched with its key.
    Endpoint,
    /// OX or OXE enrolled its own key.
    Enrollment,
    /// A pairing admitted the key for a few minutes. It cannot vouch.
    Pairing,
    #[serde(other)]
    Other,
}

impl Source {
    /// Whether a key admitted this way may vouch for others.
    pub fn may_vouch(self) -> bool {
        matches!(
            self,
            Source::Phone | Source::Operator | Source::Endpoint | Source::Enrollment
        )
    }

    fn by(self) -> &'static str {
        match self {
            Source::Phone => "by your phone",
            Source::Operator => "by the relay operator",
            Source::Endpoint => "by another OX host",
            Source::Enrollment => "by OX or OXE enrollment",
            Source::Pairing => "for a pairing",
            Source::Other => "",
        }
    }
}

/// A change to the relay setting, sent over the administration socket.
/// Deliberately not `Debug`: `Set` carries the operator token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    /// Use your own relay with its operator token.
    Set {
        url: String,
        gate: String,
        token: String,
    },
    /// The same as `Use` with [`Choice::Public`].
    Off,
    /// Use the OX relay or the public ones. [`Choice::Own`] keeps the relay
    /// already set and is refused without one.
    Use { choice: Choice },
}

/// What `ox host relay` and Settings show. Holds no token. Every field may be
/// missing from an older host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// What the host chose. `None` from a host that had no choice: its relay
    /// is `url`, or the public ones without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Choice>,
    /// The chosen relay; `None` uses iroh's public relays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    /// The listener could not reach the relay and also uses the public ones.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// When this host last vouched for its peers' keys (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_vouch: Option<i64>,
    /// Until when this host's key is admitted (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_until: Option<i64>,
    /// What admitted this host's key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// How many endpoint keys the last vouch admitted.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vouched: usize,
    /// Why the last question to the gate failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn time(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| secs.to_string())
}

fn day(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| secs.to_string())
}

impl Status {
    /// Format an address for a new pairing according to the host's relay choice.
    pub fn share_origin(&self, origin: &str) -> String {
        if self.chosen() == Choice::Ox {
            crate::pairing::branded_origin(origin)
        } else {
            origin.to_owned()
        }
    }

    /// The choice, also from a host that only knew its own relay.
    pub fn chosen(&self) -> Choice {
        match (self.choice, &self.url) {
            (Some(choice), _) => choice,
            (None, Some(_)) => Choice::Own,
            (None, None) => Choice::Public,
        }
    }

    /// Whether the key is admitted at `now` (Unix seconds).
    pub fn admitted(&self, now: i64) -> bool {
        self.admitted_until.is_some_and(|until| until > now)
    }

    /// One line for Settings: which relays the host uses and why.
    pub fn summary(&self, now: i64) -> String {
        let admitted = self
            .admitted_until
            .filter(|until| *until > now)
            .map(|until| {
                let by = self.source.map(Source::by).unwrap_or_default();
                format!(
                    "Admitted until {}{}{by}",
                    day(until),
                    if by.is_empty() { "" } else { " " }
                )
            });
        let fallback = if self.fallback {
            ". The relay is unreachable, so the public relays are used too."
        } else {
            ""
        };
        match self.chosen() {
            Choice::Public => "Using public relays".to_owned(),
            Choice::Ox => match admitted {
                Some(admitted) => format!("{admitted}{fallback}"),
                None => {
                    "Using public relays. OX on an iPhone, or a linked host that is already admitted, can add this computer to the OX relay."
                        .to_owned()
                }
            },
            Choice::Own => match admitted {
                Some(admitted) => format!(
                    "{}: {admitted}{fallback}",
                    self.url.as_deref().unwrap_or("Own relay")
                ),
                None => match &self.url {
                    Some(url) => format!("{url}: not admitted yet"),
                    None => "No relay set. Set one with ox host relay set URL.".to_owned(),
                },
            },
        }
    }

    /// The status as lines for `ox host relay` and `ox host doctor`.
    pub fn lines(&self) -> Vec<String> {
        let choice = self.chosen();
        let url = match (choice, &self.url) {
            (Choice::Public, _) | (_, None) => {
                let mut lines = vec!["Relay: iroh's public relays".to_owned()];
                if choice == Choice::Own {
                    lines.push("Own relay: not set; use ox host relay set URL".to_owned());
                }
                return lines;
            }
            (_, Some(url)) => url,
        };
        let mut lines = vec![match choice {
            Choice::Ox if self.admitted_until.is_none() => format!(
                "Relay: OX relay in Helsinki ({url}) once admitted; iroh's public relays until then"
            ),
            Choice::Ox => format!(
                "Relay: OX relay in Helsinki ({url}){}",
                if self.fallback {
                    " (unreachable; also using iroh's public relays)"
                } else {
                    ""
                }
            ),
            _ => format!(
                "Relay: {url}{}",
                if self.fallback {
                    " (unreachable; also using iroh's public relays)"
                } else {
                    ""
                }
            ),
        }];
        if let Some(gate) = &self.gate {
            lines.push(format!("Gate: {gate}"));
        }
        match self.admitted_until {
            Some(until) => lines.push(format!(
                "Admitted until: {}{}",
                time(until),
                self.source
                    .map(Source::by)
                    .filter(|by| !by.is_empty())
                    .map(|by| format!(" {by}"))
                    .unwrap_or_default()
            )),
            None if choice == Choice::Ox => lines.push(
                "Admitted: not yet; open OX on your iPhone, or link this host from an admitted one"
                    .to_owned(),
            ),
            None => {}
        }
        match self.last_vouch {
            Some(at) => lines.push(format!(
                "Last vouch: {} for {} endpoint keys",
                time(at),
                self.vouched
            )),
            None => lines.push("Last vouch: not yet".to_owned()),
        }
        if let Some(error) = &self.error {
            lines.push(format!("Gate failed: {error}"));
        }
        lines
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub(crate) use host::*;

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod host {
    use super::{Choice, Edit, OX_GATE, OX_RELAY, Source, Status, default_gate, origin};
    use crate::{server::App, state};
    use iroh::{Endpoint, RelayMap, RelayMode, RelayUrl, SecretKey, Watcher as _};
    use std::{
        collections::BTreeSet,
        io,
        path::{Path, PathBuf},
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use tokio::sync::Notify;

    const FILE: &str = "relay.json";
    /// An operator admission lasts 30 days; a daily vouch keeps a wide margin.
    const VOUCH_EVERY: Duration = Duration::from_secs(24 * 3600);
    /// An endpoint vouch lasts as long as the host's own admission, which a
    /// phone renews whenever it is used: twice a day passes that on.
    const ENDPOINT_VOUCH_EVERY: Duration = Duration::from_secs(12 * 3600);
    /// How often a host on the OX relay asks the gate about its admission.
    const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);
    /// A peer's connection asks again, at most this often, while the host
    /// may not vouch yet: the peer may just have vouched for it.
    const CHECK_ON_PEER: Duration = Duration::from_secs(60);
    const RETRY: Duration = Duration::from_secs(10 * 60);
    const MAX_IDS: usize = 64;
    /// How long the home relay may be unreachable before the public relays
    /// are added, how often that is checked, and how often the listener
    /// tries its own relay again.
    const CHECK: Duration = Duration::from_secs(30);
    const UNREACHABLE: Duration = Duration::from_secs(60);
    const RETRY_OWN: Duration = Duration::from_secs(15 * 60);
    /// The OX relay is used only while the admission lasts at least this long.
    const MARGIN: i64 = 120;
    /// Renew an opted-in host before its existing admission expires.
    const ENROLL_MARGIN: i64 = 24 * 3600;
    const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
    const ENDPOINT_VOUCH_CONTEXT: &str = "ox-relay-gate/endpoint-vouch/1";
    const STATUS_CONTEXT: &str = "ox-relay-gate/status/1";

    #[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Config {
        pub url: String,
        pub gate: String,
        token: String,
    }

    impl std::fmt::Debug for Config {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Config")
                .field("url", &self.url)
                .field("gate", &self.gate)
                .field("token", &"<redacted>")
                .finish()
        }
    }

    fn valid_token(token: &str) -> bool {
        (16..=512).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
    }

    impl Config {
        pub(crate) fn new(url: &str, gate: Option<&str>, token: &str) -> io::Result<Self> {
            let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message);
            let url = origin(url)
                .ok_or_else(|| invalid("Give the relay as https://<name>, with no path."))?;
            let gate = match gate.filter(|g| !g.trim().is_empty()) {
                Some(gate) => origin(gate)
                    .ok_or_else(|| invalid("Give the gate as https://<name>, with no path."))?,
                None => default_gate(&url)
                    .ok_or_else(|| invalid("Name the relay's gate with --gate https://<name>."))?
                    .to_owned(),
            };
            if advertised_gate(&gate).is_none() {
                return Err(invalid(
                    "The gate address is too long for the host's discovery record.",
                ));
            }
            let token = token.trim();
            if !valid_token(token) {
                return Err(invalid(
                    "The operator token is 16 to 512 printable characters without spaces.",
                ));
            }
            Ok(Self {
                url,
                gate,
                token: token.to_owned(),
            })
        }

        fn valid(&self) -> bool {
            origin(&self.url).as_ref() == Some(&self.url)
                && origin(&self.gate).as_ref() == Some(&self.gate)
                && valid_token(&self.token)
        }

        pub(crate) fn relay_url(&self) -> RelayUrl {
            self.url.parse().expect("validated relay origin")
        }
    }

    fn advertised_gate(gate: &str) -> Option<iroh::address_lookup::UserData> {
        format!("{}{gate}", crate::iroh_link::GATE_PREFIX)
            .parse()
            .ok()
    }

    /// The relay a host uses, as stored.
    #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(tag = "choice", rename_all = "snake_case")]
    pub(crate) enum Setting {
        Ox,
        Public,
        Own(Config),
    }

    /// `relay.json` as written now, or as the first release with a relay
    /// setting wrote it: only the own relay, without a choice.
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Chosen(Setting),
        Own(Config),
    }

    impl Setting {
        /// The stored setting. Without one a host uses the OX relay once it
        /// is admitted. An own relay whose file is damaged is not used: the
        /// host falls back to the public relays and sends nothing to a gate.
        pub(crate) fn load(dir: &Path) -> io::Result<Self> {
            let saved: Option<Saved> = state::read_registry(&dir.join(FILE))?;
            Ok(match saved {
                None => Setting::Ox,
                Some(Saved::Chosen(Setting::Own(config)) | Saved::Own(config)) => {
                    if config.valid() {
                        Setting::Own(config)
                    } else {
                        Setting::Public
                    }
                }
                Some(Saved::Chosen(setting)) => setting,
            })
        }

        pub(crate) fn choice(&self) -> Choice {
            match self {
                Setting::Ox => Choice::Ox,
                Setting::Public => Choice::Public,
                Setting::Own(_) => Choice::Own,
            }
        }

        /// The relay and its gate, when the choice has them.
        pub(crate) fn relay(&self) -> Option<(String, String)> {
            match self {
                Setting::Ox => Some((OX_RELAY.to_owned(), OX_GATE.to_owned())),
                Setting::Public => None,
                Setting::Own(config) => Some((config.url.clone(), config.gate.clone())),
            }
        }

        /// What the listener publishes in its address record, so a device
        /// that pairs knows where to admit itself.
        pub(crate) fn user_data(&self) -> Option<iroh::address_lookup::UserData> {
            let (_, gate) = self.relay()?;
            advertised_gate(&gate)
        }
    }

    /// Save a change to the setting.
    pub(crate) fn apply(dir: &Path, edit: Edit) -> io::Result<()> {
        let setting = match edit {
            Edit::Set { url, gate, token } => Setting::Own(Config::new(&url, Some(&gate), &token)?),
            Edit::Off
            | Edit::Use {
                choice: Choice::Public,
            } => Setting::Public,
            Edit::Use { choice: Choice::Ox } => Setting::Ox,
            Edit::Use {
                choice: Choice::Own,
            } => match Setting::load(dir)? {
                own @ Setting::Own(_) => own,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Set your own relay on the host with ox host relay set URL.",
                    ));
                }
            },
        };
        state::write_registry(dir, FILE, &setting)
    }

    /// The relays the key listener uses: only `own` when it is the home, and
    /// iroh's public ones otherwise. A relay map has no order and iroh makes
    /// the closest relay its home, so a map holding both would rarely use
    /// `own`; the public relays are added only while it is unreachable (see
    /// [`manage`]).
    pub(crate) fn relay_mode(own: Option<&RelayUrl>) -> RelayMode {
        match own {
            None => RelayMode::Default,
            Some(url) => RelayMode::Custom(RelayMap::from(url.clone())),
        }
    }

    /// The public relays: the fallback, and the map without an admission.
    pub(crate) fn fallback_relays() -> RelayMap {
        iroh::defaults::prod::default_relay_map()
    }

    pub(crate) static STATUS: Mutex<Status> = Mutex::new(Status {
        choice: None,
        url: None,
        gate: None,
        fallback: false,
        last_vouch: None,
        admitted_until: None,
        source: None,
        vouched: 0,
        error: None,
    });
    /// The setting changed: vouch or ask again, and move the listener.
    static WAKE: Notify = Notify::const_new();
    static HOME: Notify = Notify::const_new();
    /// A peer connected; it may just have vouched for this host.
    static PEER: AtomicBool = AtomicBool::new(false);

    /// The setting and what the listener and the gate did with it.
    pub(crate) fn status(dir: &Path) -> Status {
        let setting = Setting::load(dir).unwrap_or(Setting::Public);
        let mut status = STATUS.lock().unwrap().clone();
        if status.choice != Some(setting.choice()) {
            status = Status::default();
        }
        status.choice = Some(setting.choice());
        (status.url, status.gate) = setting.relay().unzip();
        if status
            .admitted_until
            .is_some_and(|until| until <= state::now())
        {
            status.admitted_until = None;
            status.source = None;
        }
        status
    }

    /// The setting changed: act on it now.
    pub(crate) fn wake() {
        WAKE.notify_one();
        HOME.notify_one();
    }

    /// A peer connected to the key listener, or a device asked about the
    /// relay: a host waiting for its admission asks the gate again soon.
    pub(crate) fn peer_connected() {
        if !PEER.swap(true, Ordering::Relaxed) {
            WAKE.notify_one();
        }
    }

    /// Valid endpoint ids, each once, in a stable order.
    pub(crate) fn vouch_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
        ids.into_iter()
            .filter(|id| {
                id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The bodies of the operator vouches for `ids`, at most 64 ids each.
    pub(crate) fn vouch_bodies(ids: &[String]) -> Vec<serde_json::Value> {
        ids.chunks(MAX_IDS)
            .map(|chunk| serde_json::json!({ "endpointIds": chunk }))
            .collect()
    }

    fn sign(key: &SecretKey, message: &str) -> String {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        B64.encode(key.sign(message.as_bytes()).to_bytes())
    }

    /// The bodies of the endpoint vouches by `key` for `ids`, at most 64 ids
    /// each, signed over
    /// `ox-relay-gate/endpoint-vouch/1\n<id>\n<issuedAt>\n<ids joined ",">`.
    pub(crate) fn endpoint_vouch_bodies(
        key: &SecretKey,
        issued_at: i64,
        ids: &[String],
    ) -> Vec<serde_json::Value> {
        let id = key.public().to_string();
        ids.chunks(MAX_IDS)
            .map(|chunk| {
                let message = format!(
                    "{ENDPOINT_VOUCH_CONTEXT}\n{id}\n{issued_at}\n{}",
                    chunk.join(",")
                );
                serde_json::json!({
                    "endpointId": id,
                    "issuedAt": issued_at,
                    "endpointIds": chunk,
                    "signature": sign(key, &message),
                })
            })
            .collect()
    }

    /// The body of the question how long `key` is admitted, signed over
    /// `ox-relay-gate/status/1\n<id>\n<issuedAt>`.
    pub(crate) fn status_request(key: &SecretKey, issued_at: i64) -> serde_json::Value {
        let id = key.public().to_string();
        let signature = sign(key, &format!("{STATUS_CONTEXT}\n{id}\n{issued_at}"));
        serde_json::json!({"endpointId": id, "issuedAt": issued_at, "signature": signature})
    }

    /// The gate's answer to a status question: until when (Unix seconds) and
    /// by what, or `None` when the key is not admitted. Fields a newer gate
    /// adds are ignored.
    pub(crate) fn parse_status(body: &serde_json::Value) -> Option<Option<(i64, Source)>> {
        #[derive(serde::Deserialize)]
        struct Answer {
            #[serde(rename = "admittedUntil")]
            admitted_until: Option<i64>,
            #[serde(default)]
            source: Option<Source>,
            #[serde(default)]
            enrolled: bool,
        }
        // `null` is an answer; a missing field is not.
        body.get("admittedUntil")?;
        let answer: Answer = serde_json::from_value(body.clone()).ok()?;
        let source = if answer.enrolled {
            Source::Enrollment
        } else {
            answer.source.unwrap_or(Source::Other)
        };
        Some(answer.admitted_until.map(|ms| (ms / 1000, source)))
    }

    /// Every endpoint key this host vouches for: its own listener key, the
    /// key it dials linked hosts with, the keys its current paired devices
    /// and incoming worker links last connected with, and the keys of the
    /// worker hosts it links to.
    pub(crate) fn known_ids(app: &App) -> Vec<String> {
        let (dir, host_key, devices, links) = {
            let state = app.state.lock().unwrap();
            (
                state.dir().to_owned(),
                state.iroh_key().ok(),
                state.relay_endpoint_ids(),
                state.worker_links_path(),
            )
        };
        let mut ids = devices;
        if let Some(key) = host_key {
            ids.push(SecretKey::from_bytes(&key).public().to_string());
        }
        if let Ok(key) = crate::iroh_link::load_or_create_key(&client_key_path(&dir)) {
            ids.push(SecretKey::from_bytes(&key).public().to_string());
        }
        for host in crate::paired_hosts::worker_links(&links).unwrap_or_default() {
            if let Some(key) = host.origin.strip_prefix(crate::iroh_link::SCHEME) {
                ids.push(key.trim_end_matches('/').to_owned());
            }
        }
        vouch_ids(ids)
    }

    /// The key this host dials other hosts with.
    pub(crate) fn client_key_path(dir: &Path) -> PathBuf {
        dir.join("iroh-client-key.json")
    }

    fn http() -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|_| "no HTTPS client".to_owned())
    }

    /// Post to the gate and read its JSON answer; any refusal is an error
    /// that names the gate's status word.
    async fn post(
        http: &reqwest::Client,
        url: String,
        authorization: Option<reqwest::header::HeaderValue>,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut request = http.post(url).json(body);
        if let Some(authorization) = authorization {
            request = request.header(reqwest::header::AUTHORIZATION, authorization);
        }
        let answer = request
            .send()
            .await
            .map_err(|e| format!("could not reach the gate: {}", e.without_url()))?;
        let status = answer.status();
        let body: Option<serde_json::Value> = answer.json().await.ok();
        match body {
            Some(body) if status.is_success() => Ok(body),
            Some(body) => Err(format!(
                "the gate answered {status} {}",
                body["status"].as_str().unwrap_or_default()
            )),
            None => Err(format!("the gate answered {status}")),
        }
    }

    /// The earliest `admittedUntil` of the answers, in Unix seconds.
    fn until(answers: &[serde_json::Value]) -> Result<i64, String> {
        answers
            .iter()
            .map(|a| a["admittedUntil"].as_i64().map(|ms| ms / 1000))
            .try_fold(i64::MAX, |least, each| {
                each.map(|each| least.min(each))
                    .ok_or_else(|| "the gate gave no admission".to_owned())
            })
    }

    async fn operator_vouch(config: &Config, ids: &[String]) -> Result<i64, String> {
        let http = http()?;
        let mut answers = Vec::new();
        for body in vouch_bodies(ids) {
            let mut authorization =
                reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.token))
                    .map_err(|_| "unusable token".to_owned())?;
            authorization.set_sensitive(true);
            let url = format!("{}/v1/operator/vouch", config.gate);
            answers.push(post(&http, url, Some(authorization), &body).await?);
        }
        until(&answers)
    }

    async fn endpoint_vouch(gate: &str, key: &SecretKey, ids: &[String]) -> Result<i64, String> {
        let http = http()?;
        let mut answers = Vec::new();
        for body in endpoint_vouch_bodies(key, now_ms(), ids) {
            let url = format!("{gate}/v1/endpoint/vouch");
            answers.push(post(&http, url, None, &body).await?);
        }
        until(&answers)
    }

    async fn admission(gate: &str, key: &SecretKey) -> Result<Option<(i64, Source)>, String> {
        let body = status_request(key, now_ms());
        let answer = post(&http()?, format!("{gate}/v1/endpoint/status"), None, &body).await?;
        parse_status(&answer).ok_or_else(|| "the gate's answer is unreadable".to_owned())
    }

    fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    /// Whether the host may use the OX relay as home: it is admitted for a
    /// while yet, by any source.
    fn ox_admitted() -> bool {
        let status = STATUS.lock().unwrap();
        status.choice == Some(Choice::Ox)
            && status
                .admitted_until
                .is_some_and(|until| until > state::now() + MARGIN)
    }

    /// Whether the last operator vouch, or the gate's last answer, admits
    /// this host now.
    fn admitted() -> bool {
        let status = STATUS.lock().unwrap();
        status.admitted_until.is_some_and(|t| t > state::now())
    }

    /// Ask, vouch and keep [`Status`] for the chosen relay: nothing for the
    /// public relays; the operator path for your own relay; for the OX relay,
    /// ask the gate how long this host is admitted every 15 minutes and soon
    /// after a peer connects while it may not vouch yet. An enabled host
    /// enrolls its own key when it has no admission or nears expiry. A host
    /// that may vouch does so for its peers at start, when one is new, and
    /// twice a day.
    pub(crate) async fn watch(app: App) {
        // Tests stay on the machine and ask no gate.
        if crate::iroh_link::stays_local() {
            return;
        }
        let (dir, mut changed) = {
            let state = app.state.lock().unwrap();
            (state.dir().to_owned(), state.changed.subscribe())
        };
        let mut vouched: Option<(Setting, BTreeSet<String>)> = None;
        // This host's admission end when it last vouched with the OX relay:
        // the gate capped its peers' admissions there.
        let mut passed_until: Option<i64> = None;
        let mut due = Instant::now();
        let mut check_due = Instant::now();
        let mut checked: Option<Instant> = None;
        loop {
            let setting = Setting::load(&dir).unwrap_or_else(|e| {
                eprintln!("ox-host: ignoring the relay setting: {e}");
                Setting::Public
            });
            {
                let mut status = STATUS.lock().unwrap();
                if status.choice != Some(setting.choice()) {
                    *status = Status {
                        choice: Some(setting.choice()),
                        fallback: status.fallback,
                        ..Status::default()
                    };
                    vouched = None;
                    due = Instant::now();
                    check_due = Instant::now();
                    checked = None;
                }
            }
            let peer = PEER.swap(false, Ordering::Relaxed);
            // Whether `due`, the next vouch, is a deadline worth waking for.
            let mut vouching = false;
            match &setting {
                Setting::Public => {
                    vouched = None;
                    due = Instant::now() + VOUCH_EVERY;
                    check_due = due;
                }
                Setting::Own(config) => {
                    vouching = true;
                    check_due = Instant::now() + VOUCH_EVERY;
                    let ids = known_ids(&app);
                    let fresh = match &vouched {
                        Some((last, done)) => {
                            last != &setting || ids.iter().any(|id| !done.contains(id))
                        }
                        None => true,
                    };
                    if fresh || Instant::now() >= due {
                        let result = operator_vouch(config, &ids).await;
                        let mut status = STATUS.lock().unwrap();
                        match result {
                            Ok(until) => {
                                status.last_vouch = Some(state::now());
                                status.admitted_until = Some(until);
                                status.source = Some(Source::Operator);
                                status.vouched = ids.len();
                                status.error = None;
                                due = Instant::now() + VOUCH_EVERY;
                            }
                            Err(error) => {
                                status.error = Some(error);
                                // Try the same set again later, not on every change.
                                due = Instant::now() + RETRY;
                            }
                        }
                        vouched = Some((setting.clone(), ids.into_iter().collect()));
                        HOME.notify_one();
                    }
                }
                Setting::Ox => {
                    let key = {
                        let state = app.state.lock().unwrap();
                        if state.iroh_enabled() {
                            state.iroh_key().ok().map(|key| SecretKey::from_bytes(&key))
                        } else {
                            None
                        }
                    };
                    if key.is_none() {
                        checked = None;
                        check_due = Instant::now() + CHECK_EVERY;
                    }
                    let may_vouch = || {
                        let status = STATUS.lock().unwrap();
                        status.admitted_until.is_some_and(|t| t > state::now())
                            && status.source.is_some_and(Source::may_vouch)
                    };
                    let asked_lately = checked.is_some_and(|at| at.elapsed() < CHECK_ON_PEER);
                    if let Some(key) = &key
                        && (checked.is_none()
                            || Instant::now() >= check_due
                            || (peer && !may_vouch() && !asked_lately))
                    {
                        let before = may_vouch();
                        let mut result = admission(OX_GATE, key).await;
                        if result.as_ref().is_ok_and(|grant| {
                            grant.is_none_or(|(until, _)| until <= state::now() + ENROLL_MARGIN)
                        }) && crate::iroh_link::enroll(key, crate::pairing::RelayBrand::Ox).await
                        {
                            result = admission(OX_GATE, key).await;
                        }
                        checked = Some(Instant::now());
                        check_due = Instant::now() + CHECK_EVERY;
                        let mut status = STATUS.lock().unwrap();
                        match result {
                            Ok(Some((until, source))) => {
                                status.admitted_until = Some(until);
                                status.source = Some(source);
                                status.error = None;
                            }
                            Ok(None) => {
                                status.admitted_until = None;
                                status.source = None;
                                status.error = None;
                            }
                            Err(error) => status.error = Some(error),
                        }
                        drop(status);
                        HOME.notify_one();
                        // Newly able to vouch, or the phone renewed this host:
                        // pass the admission on now, before the peers' lapse.
                        if !before || renewed(passed_until, STATUS.lock().unwrap().admitted_until) {
                            vouched = None;
                        }
                    }
                    if let Some(key) = &key
                        && may_vouch()
                    {
                        let own = key.public().to_string();
                        let ids: Vec<String> = known_ids(&app)
                            .into_iter()
                            .filter(|id| id != &own)
                            .collect();
                        let fresh = match &vouched {
                            Some((_, done)) => ids.iter().any(|id| !done.contains(id)),
                            None => true,
                        };
                        vouching = !ids.is_empty();
                        if !ids.is_empty() && (fresh || Instant::now() >= due) {
                            let result = endpoint_vouch(OX_GATE, key, &ids).await;
                            let mut status = STATUS.lock().unwrap();
                            match result {
                                Ok(_) => {
                                    passed_until = status.admitted_until;
                                    status.last_vouch = Some(state::now());
                                    status.vouched = ids.len();
                                    status.error = None;
                                    due = Instant::now() + ENDPOINT_VOUCH_EVERY;
                                }
                                Err(error) => {
                                    // Perhaps the admission ended: ask again
                                    // soon, but not in a loop.
                                    if error.contains("not_admitted") {
                                        check_due = checked
                                            .map_or_else(Instant::now, |at| at + CHECK_ON_PEER);
                                    }
                                    status.error = Some(error);
                                    due = Instant::now() + RETRY;
                                }
                            }
                            vouched = Some((setting.clone(), ids.into_iter().collect()));
                        }
                    } else {
                        vouched = None;
                    }
                }
            }
            let next = next_wake(vouching, due, check_due);
            tokio::select! {
                result = changed.changed() => if result.is_err() { return },
                _ = WAKE.notified() => {}
                _ = tokio::time::sleep_until(next.into()) => {}
            }
        }
    }

    /// Whether this host's admission now ends later than when it last passed
    /// it on. Its peers' admissions end where that vouch capped them, so a
    /// renewal must be passed on at once rather than at the next 12-hour vouch.
    pub(crate) fn renewed(passed_until: Option<i64>, admitted_until: Option<i64>) -> bool {
        matches!((passed_until, admitted_until), (Some(passed), Some(now)) if now > passed)
    }

    /// When the watcher wakes on its own: at the next admission check, or at
    /// the next vouch when there is something it may vouch for. A host that
    /// cannot vouch yet keeps an old vouch deadline, which must not wake it.
    pub(crate) fn next_wake(vouching: bool, due: Instant, check_due: Instant) -> Instant {
        if vouching {
            due.min(check_due)
        } else {
            check_due
        }
    }

    async fn answers(url: &RelayUrl) -> bool {
        let Ok(http) = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(5))
            .build()
        else {
            return false;
        };
        let ping = format!("{}/ping", url.as_str().trim_end_matches('/'));
        http.get(ping)
            .send()
            .await
            .is_ok_and(|a| a.status().is_success())
    }

    /// The relay the listener should make its home now, if any: your own
    /// relay always, the OX relay while admitted, none for the public ones.
    pub(crate) fn home(setting: &Setting) -> Option<RelayUrl> {
        match setting {
            Setting::Public => None,
            Setting::Own(config) => Some(config.relay_url()),
            Setting::Ox => ox_admitted().then(|| OX_RELAY.parse().expect("the OX relay URL")),
        }
    }

    /// What the listener's relay map holds, as [`manage`] keeps it.
    struct Home {
        url: RelayUrl,
        /// Since when the home relay has not been connected.
        lost: Option<Instant>,
        /// Since when the public relays are back in the map.
        fallback: Option<Instant>,
    }

    async fn add_public(endpoint: &Endpoint) {
        for relay in fallback_relays().relays::<Vec<_>>() {
            endpoint.insert_relay(relay.url.clone(), relay).await;
        }
    }

    async fn remove_public(endpoint: &Endpoint, keep: &RelayUrl) {
        for url in fallback_relays().urls::<Vec<_>>() {
            if &url != keep {
                endpoint.remove_relay(&url).await;
            }
        }
    }

    /// Keep the listener on the chosen relay as the setting and the admission
    /// change, without restarting it. With a relay as home, when it has not
    /// been connected for a minute, add iroh's public relays so devices can
    /// still reach this host; every 15 minutes after that, when the relay
    /// answers and the host is admitted, remove them again. `start` is the
    /// home the listener was built with.
    pub(crate) async fn manage(endpoint: Endpoint, dir: PathBuf, start: Option<RelayUrl>) {
        let mut current_home = start.map(|url| Home {
            url,
            lost: None,
            fallback: None,
        });
        let mut published = Setting::load(&dir).ok().and_then(|s| s.user_data());
        loop {
            let setting = Setting::load(&dir).unwrap_or(Setting::Public);
            let data = setting.user_data();
            if data != published {
                endpoint.set_user_data_for_address_lookup(data.clone());
                published = data;
            }
            let want = home(&setting);
            let current = current_home.as_ref().map(|h| h.url.clone());
            if want != current {
                match &want {
                    Some(url) => {
                        for relay in RelayMap::from(url.clone()).relays::<Vec<_>>() {
                            endpoint.insert_relay(relay.url.clone(), relay).await;
                        }
                        remove_public(&endpoint, url).await;
                    }
                    None => add_public(&endpoint).await,
                }
                if let Some(old) = current
                    && !fallback_relays().contains(&old)
                {
                    endpoint.remove_relay(&old).await;
                }
                current_home = want.map(|url| Home {
                    url,
                    lost: None,
                    fallback: None,
                });
            } else if let Some(current) = &mut current_home {
                let connected = endpoint
                    .home_relay_status()
                    .get()
                    .iter()
                    .any(|s| s.url() == &current.url && s.is_connected());
                match current.fallback {
                    None if connected => current.lost = None,
                    None => {
                        let lost = *current.lost.get_or_insert_with(Instant::now);
                        if lost.elapsed() >= UNREACHABLE {
                            add_public(&endpoint).await;
                            current.fallback = Some(Instant::now());
                        }
                    }
                    Some(at) if at.elapsed() >= RETRY_OWN => {
                        if admitted() && answers(&current.url).await {
                            remove_public(&endpoint, &current.url).await;
                            current.lost = None;
                            current.fallback = None;
                        } else {
                            current.fallback = Some(Instant::now());
                        }
                    }
                    Some(_) => {}
                }
            }
            STATUS.lock().unwrap().fallback =
                current_home.as_ref().is_some_and(|h| h.fallback.is_some());
            tokio::select! {
                _ = tokio::time::sleep(CHECK) => {}
                _ = HOME.notified() => {}
            }
        }
    }

    /// Stop reporting a fallback once the listener stops.
    pub(crate) fn listener_stopped() {
        STATUS.lock().unwrap().fallback = false;
    }
}

#[cfg(all(
    test,
    feature = "server",
    not(any(target_os = "ios", target_os = "android"))
))]
#[path = "relay_tests.rs"]
mod tests;
