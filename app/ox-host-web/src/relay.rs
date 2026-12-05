//! The host's own iroh relay, and the gate that admits endpoints to it.
//!
//! Without a setting the host uses iroh's public relays, as before. With one
//! (`ox host relay set`), the host's key listener makes that relay its home,
//! publishes the gate's origin in its address record so a device that pairs
//! can admit itself there, and vouches with the operator token for its own
//! keys and the keys of everything paired with it, every day and whenever a
//! new one appears. When the relay cannot be reached the listener falls back
//! to the public relays and returns once it answers again.
//!
//! The token is stored in `relay.json` in the host state directory, mode
//! 0600, and is never printed, logged or sent anywhere but the gate.
use serde::{Deserialize, Serialize};

/// The OX relay and the gate that admits to it: the one documented default.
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

/// A change to the relay setting, sent over the administration socket.
/// Deliberately not `Debug`: `Set` carries the operator token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Set {
        url: String,
        gate: String,
        token: String,
    },
    Off,
}

/// What `ox host relay` shows. Holds no token.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The configured relay; `None` uses iroh's public relays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    /// The listener could not reach the relay and also uses the public ones.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// When the gate last admitted this host's keys (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_vouch: Option<i64>,
    /// Until when that admission lasts (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_until: Option<i64>,
    /// How many endpoint keys the last vouch admitted.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vouched: usize,
    /// Why the last vouch failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Status {
    /// The status as lines for `ox host relay` and `ox host doctor`.
    pub fn lines(&self) -> Vec<String> {
        let Some(url) = &self.url else {
            return vec!["Relay: iroh's public relays".to_owned()];
        };
        let time = |secs: i64| {
            chrono::DateTime::from_timestamp(secs, 0)
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| secs.to_string())
        };
        let mut lines = vec![format!(
            "Relay: {url}{}",
            if self.fallback {
                " (unreachable; also using iroh's public relays)"
            } else {
                ""
            }
        )];
        if let Some(gate) = &self.gate {
            lines.push(format!("Gate: {gate}"));
        }
        match self.last_vouch {
            Some(at) => lines.push(format!(
                "Last vouch: {} for {} endpoint keys",
                time(at),
                self.vouched
            )),
            None => lines.push("Last vouch: not yet".to_owned()),
        }
        if let Some(until) = self.admitted_until {
            lines.push(format!("Admitted until: {}", time(until)));
        }
        if let Some(error) = &self.error {
            lines.push(format!("Vouch failed: {error}"));
        }
        lines
    }
}

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub(crate) use host::*;

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod host {
    use super::{Edit, Status, default_gate, origin};
    use crate::{server::App, state};
    use iroh::{Endpoint, RelayMap, RelayMode, RelayUrl, Watcher as _};
    use std::{
        collections::BTreeSet,
        io,
        path::Path,
        sync::Mutex,
        time::{Duration, Instant},
    };
    use tokio::sync::Notify;

    const FILE: &str = "relay.json";
    /// Admission lasts 30 days; a daily vouch keeps a wide margin.
    const VOUCH_EVERY: Duration = Duration::from_secs(24 * 3600);
    const RETRY: Duration = Duration::from_secs(10 * 60);
    const MAX_IDS: usize = 64;
    /// How long the home relay may be unreachable before the public relays
    /// are added, and how often the listener tries its own relay again.
    const CHECK: Duration = Duration::from_secs(30);
    const UNREACHABLE: u32 = 2;
    const RETRY_OWN: Duration = Duration::from_secs(15 * 60);
    const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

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

        pub(crate) fn load(dir: &Path) -> io::Result<Option<Self>> {
            let saved: Option<Self> = state::read_registry(&dir.join(FILE))?;
            Ok(saved.filter(|c| {
                origin(&c.url).as_ref() == Some(&c.url)
                    && origin(&c.gate).as_ref() == Some(&c.gate)
                    && valid_token(&c.token)
            }))
        }

        pub(crate) fn relay_url(&self) -> RelayUrl {
            self.url.parse().expect("validated relay origin")
        }

        /// What the listener publishes in its address record, so a device
        /// that pairs knows where to admit itself.
        pub(crate) fn user_data(&self) -> Option<iroh::address_lookup::UserData> {
            format!("{}{}", crate::iroh_link::GATE_PREFIX, self.gate)
                .parse()
                .ok()
        }
    }

    /// Save or remove the setting.
    pub(crate) fn apply(dir: &Path, edit: Edit) -> io::Result<()> {
        match edit {
            Edit::Set { url, gate, token } => {
                let config = Config::new(&url, Some(&gate), &token)?;
                state::write_registry(dir, FILE, &Some(config))
            }
            Edit::Off => match std::fs::remove_file(dir.join(FILE)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        }
    }

    /// The relays the key listener starts with: iroh's public ones without a
    /// setting, and only the configured relay with one. A relay map has no
    /// order and iroh makes the closest relay its home, so a map holding both
    /// would rarely use the configured one; the public relays are added only
    /// while it is unreachable (see [`keep_home`]).
    pub(crate) fn relay_mode(config: Option<&Config>) -> RelayMode {
        match config {
            None => RelayMode::Default,
            Some(config) => RelayMode::Custom(RelayMap::from(config.relay_url())),
        }
    }

    /// The fallback while the configured relay is unreachable.
    pub(crate) fn fallback_relays() -> RelayMap {
        iroh::defaults::prod::default_relay_map()
    }

    static STATUS: Mutex<Status> = Mutex::new(Status {
        url: None,
        gate: None,
        fallback: false,
        last_vouch: None,
        admitted_until: None,
        vouched: 0,
        error: None,
    });
    static WAKE: Notify = Notify::const_new();

    /// The setting and what the listener and the vouches did with it.
    pub(crate) fn status(dir: &Path) -> Status {
        let Ok(Some(config)) = Config::load(dir) else {
            return Status::default();
        };
        let mut status = STATUS.lock().unwrap().clone();
        status.url = Some(config.url);
        status.gate = Some(config.gate);
        status
    }

    /// Vouch again now: the setting changed.
    pub(crate) fn wake() {
        WAKE.notify_one();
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
            ids.push(iroh::SecretKey::from_bytes(&key).public().to_string());
        }
        if let Ok(key) = crate::iroh_link::load_or_create_key(&client_key_path(&dir)) {
            ids.push(iroh::SecretKey::from_bytes(&key).public().to_string());
        }
        for host in crate::paired_hosts::worker_links(&links).unwrap_or_default() {
            if let Some(key) = host.origin.strip_prefix(crate::iroh_link::SCHEME) {
                ids.push(key.trim_end_matches('/').to_owned());
            }
        }
        vouch_ids(ids)
    }

    /// The key this host dials other hosts with.
    pub(crate) fn client_key_path(dir: &Path) -> std::path::PathBuf {
        dir.join("iroh-client-key.json")
    }

    async fn vouch(config: &Config, ids: &[String]) -> Result<i64, String> {
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|_| "no HTTPS client".to_owned())?;
        let mut until = i64::MAX;
        for body in vouch_bodies(ids) {
            let mut authorization =
                reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.token))
                    .map_err(|_| "unusable token".to_owned())?;
            authorization.set_sensitive(true);
            let answer = http
                .post(format!("{}/v1/operator/vouch", config.gate))
                .header(reqwest::header::AUTHORIZATION, authorization)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("could not reach the gate: {}", e.without_url()))?;
            let status = answer.status();
            #[derive(serde::Deserialize)]
            struct Answer {
                status: String,
                #[serde(default, rename = "admittedUntil")]
                admitted_until: Option<i64>,
            }
            let answer: Option<Answer> = answer.json().await.ok();
            match answer {
                Some(Answer {
                    admitted_until: Some(ms),
                    ..
                }) if status.is_success() => until = until.min(ms / 1000),
                Some(answer) => {
                    return Err(format!("the gate answered {status} {}", answer.status));
                }
                None => return Err(format!("the gate answered {status}")),
            }
        }
        Ok(until)
    }

    /// Vouch for [`known_ids`] at start, whenever one is new, whenever the
    /// setting changes, and every day.
    pub(crate) async fn watch(app: App) {
        let (dir, mut changed) = {
            let state = app.state.lock().unwrap();
            (state.dir().to_owned(), state.changed.subscribe())
        };
        let mut vouched: Option<(Config, BTreeSet<String>)> = None;
        let mut due = Instant::now();
        loop {
            match Config::load(&dir) {
                Ok(Some(config)) => {
                    let ids = known_ids(&app);
                    let fresh = match &vouched {
                        Some((last, done)) => {
                            last != &config || ids.iter().any(|id| !done.contains(id))
                        }
                        None => true,
                    };
                    if fresh || Instant::now() >= due {
                        let result = vouch(&config, &ids).await;
                        let mut status = STATUS.lock().unwrap();
                        match result {
                            Ok(until) => {
                                status.last_vouch = Some(state::now());
                                status.admitted_until = Some(until);
                                status.vouched = ids.len();
                                status.error = None;
                                vouched = Some((config, ids.into_iter().collect()));
                                due = Instant::now() + VOUCH_EVERY;
                            }
                            Err(error) => {
                                status.error = Some(error);
                                // Try the same set again later, not on every change.
                                vouched = Some((config, ids.into_iter().collect()));
                                due = Instant::now() + RETRY;
                            }
                        }
                    }
                }
                _ => {
                    vouched = None;
                    let mut status = STATUS.lock().unwrap();
                    *status = Status {
                        fallback: status.fallback,
                        ..Status::default()
                    };
                    drop(status);
                    due = Instant::now() + VOUCH_EVERY;
                }
            }
            tokio::select! {
                result = changed.changed() => if result.is_err() { return },
                _ = WAKE.notified() => {}
                _ = tokio::time::sleep_until(due.into()) => {}
            }
        }
    }

    /// Whether the last vouch succeeded and still holds.
    fn admitted() -> bool {
        let status = STATUS.lock().unwrap();
        status.error.is_none() && status.admitted_until.is_some_and(|t| t > state::now())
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

    /// Keep the configured relay as the listener's home. When it has not been
    /// connected for a minute, add iroh's public relays so devices can still
    /// reach this host. Every 15 minutes after that, when the relay answers
    /// and the host is admitted, remove them again.
    pub(crate) async fn keep_home(endpoint: Endpoint, own: RelayUrl) {
        let mut misses = 0;
        let mut since: Option<Instant> = None;
        loop {
            tokio::time::sleep(CHECK).await;
            match since {
                None => {
                    let home = endpoint.home_relay_status().get();
                    if home.iter().any(|s| s.url() == &own && s.is_connected()) {
                        misses = 0;
                        continue;
                    }
                    misses += 1;
                    if misses < UNREACHABLE {
                        continue;
                    }
                    for relay in fallback_relays().relays::<Vec<_>>() {
                        endpoint.insert_relay(relay.url.clone(), relay).await;
                    }
                    since = Some(Instant::now());
                    STATUS.lock().unwrap().fallback = true;
                }
                Some(at) if at.elapsed() >= RETRY_OWN => {
                    if !(admitted() && answers(&own).await) {
                        since = Some(Instant::now());
                        continue;
                    }
                    for url in fallback_relays().urls::<Vec<_>>() {
                        if url != own {
                            endpoint.remove_relay(&url).await;
                        }
                    }
                    misses = 0;
                    since = None;
                    STATUS.lock().unwrap().fallback = false;
                }
                Some(_) => {}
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
