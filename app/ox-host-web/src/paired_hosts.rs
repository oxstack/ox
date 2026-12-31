//! Paired host directory and signed operator settings.
mod keys;
use crate::{
    client::{self, Invitation, PairedClient},
    host_updates,
};
use ox_desk_core::{
    host_protocol::{Client, Server, VERSION},
    settings_protocol::{self as protocol, KeySelection, TransferredKey, model::Snapshot},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

pub(super) fn directory() -> io::Result<PathBuf> {
    ox_desk_core::desktop_behavior::directory()
        .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))
}
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedHost {
    // Used in local state filenames. Validate even when reading an older directory.
    #[serde(deserialize_with = "host_id")]
    pub id: String,
    pub name: String,
    pub origin: String,
    pub(crate) key_id: String,
    storage: keys::Storage,
    #[serde(skip)]
    background: bool,
    #[serde(skip)]
    #[cfg(feature = "server")]
    pub(crate) web_destination: bool,
    #[serde(skip)]
    client: Arc<OnceLock<PairedClient>>,
}
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
fn host_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let id = String::deserialize(d)?;
    if valid_id(&id) {
        Ok(id)
    } else {
        Err(serde::de::Error::custom("Invalid saved host ID"))
    }
}
pub fn list() -> io::Result<Vec<SavedHost>> {
    read_hosts(&directory()?.join("hosts.json"))
}
pub(crate) fn read_hosts(path: &Path) -> io::Result<Vec<SavedHost>> {
    match std::fs::File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(io::BufReader::new(file))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}
#[cfg(feature = "server")]
pub(crate) fn destinations(path: &Path) -> io::Result<Vec<SavedHost>> {
    let mut hosts = read_hosts(path)?;
    for host in &mut hosts {
        host.web_destination = true;
    }
    for desktop in list()? {
        if !hosts
            .iter()
            .any(|h| h.id == desktop.id || h.origin == desktop.origin)
        {
            hosts.push(desktop);
        }
    }
    for host in &mut hosts {
        host.background = true;
    }
    Ok(hosts)
}
#[cfg(feature = "server")]
pub fn worker_links(path: &Path) -> io::Result<Vec<SavedHost>> {
    let mut rows = read_hosts(path)?;
    for row in &mut rows {
        row.background = true;
    }
    Ok(rows)
}
impl SavedHost {
    pub fn pairing_id(&self) -> &str {
        &self.key_id
    }
    pub fn same_pairing(&self, other: &Self) -> bool {
        self.id == other.id && self.key_id == other.key_id
    }
    #[cfg(test)]
    pub(crate) fn for_test(id: &str, name: &str, origin: &str, paired: PairedClient) -> Self {
        let lock = OnceLock::new();
        let _ = lock.set(paired);
        Self {
            id: id.into(),
            name: name.into(),
            origin: origin.into(),
            key_id: "00000000000000000000000000000000".into(),
            storage: keys::Storage::Keychain,
            background: true,
            #[cfg(feature = "server")]
            web_destination: true,
            client: Arc::new(lock),
        }
    }
    pub fn client(&self) -> io::Result<&PairedClient> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        let c = PairedClient::new(
            &self.origin,
            &keys::load(&self.key_id, self.storage, self.background)?,
        )?;
        let _ = self.client.set(c);
        Ok(self.client.get().unwrap())
    }
    pub fn settings(&self, value: Value) -> io::Result<Value> {
        let c = self.client()?;
        client::runtime()?.block_on(c.settings(value))
    }
    pub fn updates(&self, command: host_updates::Command) -> io::Result<host_updates::Status> {
        Ok(serde_json::from_value(
            self.settings(host_updates::request(command))?,
        )?)
    }
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        self.settings(json!({"action":"read_rows"}))
            .and_then(|v| Ok(serde_json::from_value(v)?))
            .map_err(|e| e.to_string())
    }
    pub fn models(&self) -> Result<Vec<String>, String> {
        self.settings(json!({"action":"models"}))
            .and_then(|v| Ok(serde_json::from_value(v)?))
            .map_err(|e| e.to_string())
    }
    pub fn choose(
        &self,
        path: &std::path::Path,
        route: &ox_desk_core::store::Route,
    ) -> io::Result<PathBuf> {
        client::runtime()?.block_on(self.client()?.choose_project(path, route))
    }
    pub fn folders(&self, path: Option<PathBuf>, after: Option<String>) -> io::Result<Folders> {
        self.folders_with_options(path, after, false)
    }
    pub fn folders_with_options(
        &self,
        path: Option<PathBuf>,
        after: Option<String>,
        show_hidden: bool,
    ) -> io::Result<Folders> {
        Ok(serde_json::from_value(self.settings(
            browse_folders_request(path, after, show_hidden),
        )?)?)
    }
    pub fn create_folder(&self, parent: PathBuf, name: String) -> io::Result<PathBuf> {
        let reply = self.settings(json!({
            "action": "create_folder",
            "parent": parent,
            "name": name,
        }))?;
        reply["path"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("Host did not return created folder path"))
    }
    /// What the host's session protocol advertises in its `Hello`, such as
    /// `host_protocol::CREATE_FOLDER`. One short-lived session.
    pub fn capabilities(&self) -> io::Result<Vec<String>> {
        let mut socket = client::runtime()?.block_on(self.client()?.session())?;
        socket.set_read_timeout(Some(Duration::from_secs(15)))?;
        ox_desk_core::host_protocol::write_frame(&mut socket, &Client::Hello { version: VERSION })?;
        match ox_desk_core::host_protocol::read_frame(&mut BufReader::new(socket))? {
            Server::Hello { capabilities, .. } => Ok(capabilities),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other("The host did not answer its handshake.")),
        }
    }
    pub fn revoke(&self) -> io::Result<()> {
        client::runtime()?.block_on(self.client()?.revoke_self())?;
        self.forget()
    }
    pub fn forget(&self) -> io::Result<()> {
        self.forget_from(&directory()?.join("hosts.json"))
    }
    pub(crate) fn forget_from(&self, registry: &Path) -> io::Result<()> {
        // Keep the reference available if the OS key store needs to be unlocked.
        keys::remove(&self.key_id, self.storage)?;
        ox_desk_core::state_file::update_preference_at(
            registry,
            Vec::new,
            |mut rows: Vec<SavedHost>| {
                rows.retain(|s| !s.same_pairing(self));
                rows
            },
        )
    }
    /// Whether this pairing was made through Tailscale, which OX no longer
    /// uses. It cannot be opened; it can only be removed.
    pub fn is_legacy_tailscale(&self) -> bool {
        crate::is_legacy_tailscale(&self.origin)
    }
    /// Remember the name the host reports now, so a rename on the host shows
    /// up in this desktop's lists. Returns whether the saved name changed.
    pub fn save_name(&self, name: &str) -> io::Result<bool> {
        self.save_name_at(&directory()?.join("hosts.json"), name)
    }
    pub(crate) fn save_name_at(&self, registry: &Path, name: &str) -> io::Result<bool> {
        let name = name.trim();
        // Compare with the registry, not this snapshot: the desktop keeps the
        // snapshot it opened with, so a rename back to its name must still land.
        if name.is_empty() || name.chars().count() > 128 {
            return Ok(false);
        }
        let mut changed = false;
        ox_desk_core::state_file::update_preference_at(
            registry,
            Vec::new,
            |mut rows: Vec<SavedHost>| {
                for row in rows.iter_mut().filter(|row| row.same_pairing(self)) {
                    if row.name != name {
                        row.name = name.to_owned();
                        changed = true;
                    }
                }
                rows
            },
        )?;
        Ok(changed)
    }
    pub fn connect(&self) -> io::Result<std::os::unix::net::UnixStream> {
        let c = self.client()?;
        client::runtime()?.block_on(c.session())
    }
}
/// Build the `browse_folders` request payload. Omits `show_hidden` when false so
/// hosts on the previous release (which use `deny_unknown_fields`) accept ordinary
/// folder browsing without failing.
pub(crate) fn browse_folders_request(
    path: Option<PathBuf>,
    after: Option<String>,
    show_hidden: bool,
) -> Value {
    if show_hidden {
        json!({
            "action": "browse_folders",
            "path": path,
            "after": after,
            "show_hidden": true,
        })
    } else {
        json!({
            "action": "browse_folders",
            "path": path,
            "after": after,
        })
    }
}

pub fn device_label() -> String {
    let mut bytes = [0_u8; 256];
    // POSIX gethostname can leave a truncated name unterminated.
    if unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) } == 0 {
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        let label: String = String::from_utf8_lossy(&bytes[..end])
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        if !label.trim().is_empty() {
            return label;
        }
    }
    "OX Desktop".into()
}

pub fn desktop_pairing_label() -> String {
    crate::devices::pairing_label(&device_label(), "OX Desktop")
}

pub fn pair(address: &str, code: &str, label: &str) -> io::Result<SavedHost> {
    pair_invitation(address, code, label).map(|(host, _)| host)
}
/// Pair this desktop by an invitation and report what the invitation
/// granted, when the host said so. The same invitation may also grant a
/// worker link, which this machine's host redeems separately.
pub fn pair_invitation(
    address: &str,
    code: &str,
    label: &str,
) -> io::Result<(SavedHost, Option<crate::Grants>)> {
    let invite = Invitation::parse(address, code)?;
    let origin = invite.origin.clone();
    let credential = client::runtime()?.block_on(client::register_as(invite, label, None))?;
    let grants = credential.invitation_grants();
    let host = finish(
        origin,
        credential,
        &directory()?.join("hosts.json"),
        false,
        None,
        |_, _| true,
    )?;
    Ok((host, grants))
}
/// Pair with a host that is waiting for a device, using the pairing window its
/// operator opened instead of an invitation.
pub fn pair_window(origin: &str, label: &str) -> io::Result<SavedHost> {
    let origin = window_origin(origin)?;
    enroll_window(
        &origin,
        label,
        &directory()?.join("hosts.json"),
        false,
        None,
        |_, _| true,
    )
}
/// The origin to ask for a pairing window. A bare host, or one with no port,
/// is completed the way `ox host pair` prints it.
pub(crate) use crate::pairing::window_origin;
/// True when an address alone names a host that is waiting, with no invitation
/// fragment and no typed code. An invitation link carries its code in
/// `#pair=` and is redeemed as one.
pub fn window_address(address: &str, code: &str) -> bool {
    code.trim().is_empty() && !address.contains("#pair=")
}
#[cfg(feature = "server")]
pub(crate) fn enroll(
    invite: Invitation,
    label: &str,
    registry: &Path,
    background: bool,
    worker_source: Option<&str>,
    accept: impl FnOnce(&[SavedHost], &SavedHost) -> bool,
) -> io::Result<SavedHost> {
    let origin = invite.origin.clone();
    let rt = client::runtime()?;
    let credential = rt.block_on(client::register_as(invite, label, worker_source))?;
    finish(
        origin,
        credential,
        registry,
        background,
        worker_source,
        accept,
    )
}
/// Pair with a host whose operator opened a pairing window, without carrying
/// an invitation to it.
pub(crate) fn enroll_window(
    origin: &str,
    label: &str,
    registry: &Path,
    background: bool,
    worker_source: Option<&str>,
    accept: impl FnOnce(&[SavedHost], &SavedHost) -> bool,
) -> io::Result<SavedHost> {
    let rt = client::runtime()?;
    let credential = rt.block_on(client::register_window(origin, label, worker_source))?;
    finish(
        credential.origin().to_owned(),
        credential,
        registry,
        background,
        worker_source,
        accept,
    )
}
fn finish(
    origin: String,
    credential: client::Credential,
    registry: &Path,
    background: bool,
    worker_source: Option<&str>,
    accept: impl FnOnce(&[SavedHost], &SavedHost) -> bool,
) -> io::Result<SavedHost> {
    let rt = client::runtime()?;
    let revoke = |client: &PairedClient| {
        if worker_source.is_some() {
            let _ = rt.block_on(client.worker_request(json!({"action":"revoke_self"})));
        } else {
            let _ = rt.block_on(client.revoke_self());
        }
    };
    let client = PairedClient::new(&origin, &credential).inspect_err(|_| {
        let _ = credential.discard_key();
    })?;
    let host = prepare_pairing(origin, &credential, &client, background, worker_source)
        .inspect_err(|_| {
            revoke(&client);
            let _ = credential.discard_key();
        })?;
    let mut old = Vec::new();
    let mut duplicate = false;
    let saved = ox_desk_core::state_file::update_preference_at(
        registry,
        Vec::new,
        |mut rows: Vec<SavedHost>| {
            if !accept(&rows, &host) {
                duplicate = true;
                return rows;
            }
            rows.retain(|r| {
                if r.id == host.id || r.origin == host.origin {
                    old.push(r.clone());
                    false
                } else {
                    true
                }
            });
            rows.push(host.clone());
            rows
        },
    );
    if saved.is_err() || duplicate {
        revoke(&client);
        let _ = keys::remove(&host.key_id, host.storage);
        saved?;
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "This host is already paired.",
        ));
    }
    for mut previous in old {
        previous.background = background;
        if let Ok(client) = previous.client() {
            revoke(client);
        }
        let _ = keys::remove(&previous.key_id, previous.storage);
    }
    Ok(host)
}
fn prepare_pairing(
    origin: String,
    credential: &client::Credential,
    client: &PairedClient,
    background: bool,
    worker_source: Option<&str>,
) -> io::Result<SavedHost> {
    let (id, name) = if let Some(source) = worker_source {
        let info = client::runtime()?.block_on(client.worker_request(json!({"action":"info"})))?;
        if info["grant"]["source"].as_str() != Some(source) {
            return Err(io::Error::other(
                "The receiving host did not bind this link to its source",
            ));
        }
        (
            info["id"].as_str().map(str::to_owned),
            info["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        )
    } else {
        operator_identity(client)?
    };
    let id = id
        .filter(|s| valid_id(s))
        .ok_or_else(|| io::Error::other("Update this OX host to report its identity."))?;
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let key_id = format!("{:032x}", u128::from_be_bytes(nonce));
    let storage = keys::save(&key_id, credential, background)?;
    Ok(SavedHost {
        id,
        name: name
            .or_else(|| credential.host_name().map(str::to_owned))
            .unwrap_or_else(|| origin.clone()),
        origin,
        key_id,
        storage,
        background,
        #[cfg(feature = "server")]
        web_destination: background,
        client: Arc::new(OnceLock::from(client.clone())),
    })
}

fn operator_identity(client: &PairedClient) -> io::Result<(Option<String>, Option<String>)> {
    let mut socket = client::runtime()?.block_on(client.session())?;
    socket.set_read_timeout(Some(Duration::from_secs(15)))?;
    ox_desk_core::host_protocol::write_frame(&mut socket, &Client::Hello { version: VERSION })?;
    let frame = ox_desk_core::host_protocol::read_frame(&mut BufReader::new(socket))?;
    let Server::Hello {
        host: Some(info), ..
    } = frame
    else {
        return Err(io::Error::other(
            "Update this OX host to report its identity.",
        ));
    };
    Ok((info.id, info.name))
}

#[derive(Deserialize)]
pub struct Folders {
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    pub folders: Vec<String>,
    pub more: bool,
}

#[derive(Serialize)]
pub struct ReviewRow {
    pub key: KeySelection,
    pub status: String,
    pub selected: bool,
    pub available: bool,
}
pub struct KeyTransferReceipt {
    pub sent: usize,
    needs_setup: Option<usize>,
}

impl KeyTransferReceipt {
    pub fn message(&self, host: &str) -> String {
        let sent = self.sent;
        let keys = if sent == 1 { "key" } else { "keys" };
        let mut message = format!("Sent {sent} {keys} to {host}.");
        match self.needs_setup {
            Some(0) => {}
            Some(1) => message.push_str(" 1 key still needs endpoint setup on the destination."),
            Some(count) => message.push_str(&format!(
                " {count} keys still need endpoint setup on the destination."
            )),
            None => message.push_str(" Check provider setup on the destination."),
        }
        message
    }
}

pub struct KeyReview {
    pub host: SavedHost,
    pub rows: Vec<ReviewRow>,
    pub(crate) source: String,
    pub(crate) target: String,
}
impl KeyReview {
    pub fn prepare(host: SavedHost, local: Snapshot) -> io::Result<Self> {
        let remote: Snapshot =
            serde_json::from_value(host.settings(json!({"action":"read_rows"}))?)?;
        let rows = local
            .credentials
            .into_iter()
            .filter(|r| r.saved || r.configured && r.environment)
            .map(|r| {
                let conflicting = remote
                    .credentials
                    .iter()
                    .any(|v| v.name == r.name && v.scope != r.scope && (v.configured || v.saved));
                let prior = remote
                    .credentials
                    .iter()
                    .find(|other| other.saved && other.name == r.name);
                let mut status = match prior {
                    Some(existing) => format!("Replace key for {}", existing.scope),
                    None => "Add key".into(),
                };
                let environment = remote
                    .credentials
                    .iter()
                    .any(|d| d.name == r.name && d.environment);
                if environment {
                    status.push_str(" · server environment takes precedence");
                }
                if !remote
                    .credentials
                    .iter()
                    .any(|d| d.name == r.name && d.scope == r.scope && d.configured)
                {
                    status.push_str(" · the destination may need endpoint setup");
                }
                let selection = KeySelection {
                    name: r.name,
                    scope: r.scope,
                };
                if conflicting {
                    status = "This name belongs to another endpoint on the host".into();
                }
                ReviewRow {
                    key: selection,
                    status,
                    selected: !conflicting && prior.is_none() && !environment,
                    available: !conflicting,
                }
            })
            .collect();
        Ok(Self {
            host,
            rows,
            source: local.revisions.keys,
            target: remote.revisions.keys,
        })
    }
    pub fn send(
        self,
        export: impl FnOnce(protocol::Request) -> Result<Vec<TransferredKey>, String>,
    ) -> io::Result<KeyTransferReceipt> {
        let selected: Vec<_> = self
            .rows
            .into_iter()
            .filter(|row| row.available && row.selected)
            .map(|row| row.key)
            .collect();
        let count = selected.len();
        if count == 0 {
            return Err(io::Error::other("Select at least one API key."));
        }
        let keys: Vec<TransferredKey> = export(protocol::Request::ExportKeys {
            revision: self.source,
            selected: selected.clone(),
        })
        .map_err(io::Error::other)?;
        let action = serde_json::to_value(protocol::Request::ImportKeys {
            revision: self.target,
            keys,
        })?;
        match serde_json::from_value(self.host.settings(action)?)? {
            protocol::model::Outcome::Applied => {
                let needs_setup = self
                    .host
                    .settings(json!({"action":"read_rows"}))
                    .ok()
                    .and_then(|rows| serde_json::from_value::<Snapshot>(rows).ok())
                    .map(|rows| {
                        selected
                            .iter()
                            .filter(|key| {
                                !rows.credentials.iter().any(|row| {
                                    row.name == key.name && row.scope == key.scope && row.configured
                                })
                            })
                            .count()
                    });
                Ok(KeyTransferReceipt {
                    sent: count,
                    needs_setup,
                })
            }
            protocol::model::Outcome::ChangedOnDisk { .. } => Err(io::Error::other(
                "The server’s keys changed. Review the transfer again.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SavedHost, read_hosts, window_address, window_origin};

    #[test]
    fn a_rename_on_the_host_reaches_the_saved_row_only() {
        let dir = tempfile::tempdir().unwrap();
        let registry = dir.path().join("hosts.json");
        let row = |id: &str, key: &str, name: &str| {
            serde_json::json!({
                "id": id, "name": name, "key_id": key, "storage": "Keychain",
                "origin": format!("iroh://{}", key.repeat(64 / key.len())),
            })
        };
        std::fs::write(
            &registry,
            serde_json::to_vec(&[
                row("0123abcd-0123-4abc-8def-0123456789ab", "a", "Studio"),
                row("0123abcd-0123-4abc-8def-0123456789ac", "b", "Laptop"),
            ])
            .unwrap(),
        )
        .unwrap();
        let hosts = read_hosts(&registry).unwrap();
        let studio: &SavedHost = &hosts[0];
        assert!(!studio.save_name_at(&registry, " Studio ").unwrap());
        assert!(!studio.save_name_at(&registry, "  ").unwrap());
        assert!(studio.save_name_at(&registry, "Big studio").unwrap());
        let names: Vec<_> = read_hosts(&registry)
            .unwrap()
            .into_iter()
            .map(|h| h.name)
            .collect();
        assert_eq!(names, ["Big studio", "Laptop"]);
        // Renamed back while this snapshot still says "Studio".
        assert!(studio.save_name_at(&registry, "Studio").unwrap());
        assert_eq!(read_hosts(&registry).unwrap()[0].name, "Studio");
    }
    #[test]
    fn an_invitation_link_is_never_mistaken_for_a_waiting_host() {
        let host = format!("iroh://{}", "a".repeat(64));
        // A pasted invitation carries its code in the fragment.
        assert!(!window_address(&format!("{host}/#pair=abc"), ""));
        assert!(window_address(&host, ""));
        assert!(window_address(&host, "  "));
        // A typed code is redeemed as an invitation.
        assert!(!window_address(&host, "Y02Z-1NET-TDH8"));
    }
    #[test]
    fn a_waiting_host_needs_only_its_key_address() {
        let host = format!("iroh://{}", "a".repeat(64));
        assert_eq!(window_origin(&format!(" {host}/ ")).unwrap(), host);
        assert!(window_origin("lab.tail1234.ts.net").is_err());
        assert!(window_origin("https://lab.tail1234.ts.net:7443/").is_err());
        assert!(window_origin("https://example.com").is_err());
        assert!(window_origin("").is_err());
    }
    #[test]
    fn browse_folders_omits_show_hidden_when_false_for_previous_host_compat() {
        let default_req =
            super::browse_folders_request(Some(std::path::PathBuf::from("/srv/work")), None, false);
        assert_eq!(
            default_req,
            serde_json::json!({
                "action": "browse_folders",
                "path": "/srv/work",
                "after": null,
            })
        );
        assert!(default_req.get("show_hidden").is_none());

        let hidden_req = super::browse_folders_request(
            Some(std::path::PathBuf::from("/srv/work")),
            Some("a".into()),
            true,
        );
        assert_eq!(
            hidden_req,
            serde_json::json!({
                "action": "browse_folders",
                "path": "/srv/work",
                "after": "a",
                "show_hidden": true,
            })
        );
    }
}
