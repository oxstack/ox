use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

pub const SOCKET: &str = "remote-admin.sock";
pub fn socket_path(state_dir: &Path) -> PathBuf {
    named_socket_path(state_dir, SOCKET)
}

/// Both Darwin and Linux limit sockaddr_un. Isolate long state paths by owner and a stable hash.
pub(crate) fn named_socket_path(state_dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let path = state_dir.join(name);
    if path.as_os_str().as_bytes().len() < 100 {
        return path;
    }
    let hash = state_dir
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        });
    Path::new("/tmp")
        .join(format!("ox-remote-{}-{hash:016x}", unsafe {
            libc::geteuid()
        }))
        .join(name)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    HostProfile {
        edit: Option<crate::host_profile::Edit>,
    },
    PushService {
        edit: Option<crate::push_service::Edit>,
    },
    Update {
        command: crate::host_updates::Command,
    },
    Status,
    /// Answer on the host's own key, or stop doing so. This is remote access.
    Iroh {
        enabled: bool,
    },
    /// Make an invitation. `grants` is what its holder may become here.
    Pair {
        #[serde(default)]
        grants: Grants,
        /// Older desktops asked for terminal access with this field alone.
        /// Accepted for one release; it adds terminal access to `grants`.
        #[serde(default, skip_serializing)]
        terminal: bool,
    },
    WorkerLinks {
        command: WorkerLinkAction,
    },
    #[cfg(feature = "client")]
    WorkerAccess {
        id: String,
        before: WorkerGrant,
        may_launch: bool,
        ceiling: ox_desk_core::modes::Level,
        /// `None` leaves the link's memory-sync grant unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        may_sync_memory: Option<bool>,
        /// `None` leaves the destination's session-move permission unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        may_accept_moves: Option<bool>,
    },
    /// Open a window in which a device may ask to pair without an
    /// invitation code. Each request waits for the operator's decision.
    OpenWindow,
    CloseWindow,
    ApprovePending {
        id: String,
    },
    DenyPending {
        id: String,
    },
    Revoke {
        id: String,
    },
    TerminalGrant {
        id: String,
        enabled: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    #[default]
    Phone,
    Desktop,
    Host,
}

#[cfg(feature = "client")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerGrant {
    /// Stable ID of the OX host that redeemed this invitation.
    pub source: String,
    pub may_launch: bool,
    /// Receiver-side grant for `/api/memory/sync`. New links start with it
    /// on. A link stored without the field reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_sync_memory: bool,
    /// Whether this destination accepts session moves from the source. New
    /// links start with it on. A link stored without the field reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_accept_moves: bool,
    pub ceiling: ox_desk_core::modes::Level,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    #[serde(default)]
    pub class: DeviceClass,
    #[cfg(feature = "client")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerGrant>,
    #[serde(default)]
    pub terminal: bool,
    pub id: String,
    pub label: String,
    /// Which door the device paired through. Every device paired today has
    /// `iroh_link::LOGIN`; any other value is a pairing made through
    /// Tailscale, which the host drops when it loads its registry.
    pub login: String,
    pub last_used: i64,
}

/// A device the host dropped because it had paired through Tailscale. Listed
/// so the operator learns why it stopped working and pairs it again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegacyPairing {
    pub label: String,
    #[serde(default)]
    pub class: DeviceClass,
    /// When the host dropped it. The note is kept as long as an unused
    /// pairing would have been.
    #[serde(default)]
    pub dropped_at: i64,
}

#[derive(Serialize, Deserialize)]
pub struct Pairing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_code: Option<String>,
    pub url: String,
    pub qr_svg: String,
    pub expires_at: i64,
    /// What the invitation lets its holder become on this host.
    #[serde(default)]
    pub grants: Grants,
}

/// A deliberate pairing window. While it is open, a device that reaches this
/// host's key may ask to pair without an invitation code.
#[derive(Clone, Serialize, Deserialize)]
pub struct PairingWindow {
    pub expires_at: i64,
    /// How many devices it has admitted so far.
    #[serde(default)]
    pub paired: u8,
}

/// A device that asked to pair while a window was open, waiting for the
/// operator on this host to accept or decline it. The window is only the
/// advertisement; this is the decision.
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingPair {
    pub id: String,
    pub label: String,
    /// Required by Desktop of the previous release; always the key login now.
    #[serde(default)]
    pub login: String,
    pub class: DeviceClass,
    /// The role the device asked for, which the operator approves.
    pub role: Role,
    pub expires_at: i64,
    /// Set once the operator accepted. The device is registered, and its next
    /// poll collects the credential.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approved: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<crate::host_profile::HostProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_service: Option<crate::push_service::PushService>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<crate::host_updates::Status>,
    /// Whether the host answers on its key.
    pub enabled: bool,
    /// Always 0. Desktop of the previous release requires this field in every
    /// reply, so it is still sent; remove it with that release's support.
    #[serde(default)]
    pub port: u16,
    /// The host's key address (`iroh://…`) while it answers on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh: Option<String>,
    /// The local socket addresses the key listener is bound to, so a test or
    /// a diagnostic on this machine can reach it without a relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iroh_sockets: Vec<std::net::SocketAddr>,
    /// The key listener's home relay, which other devices use to find it
    /// and to reach it when no direct path works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay: Option<RelayHealth>,
    pub devices: Vec<Device>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worker_hosts: Vec<Device>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_links: Option<serde_json::Value>,
    pub pairing: Option<Pairing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<PairingWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingPair>,
    /// Pairings the host dropped because they were made through Tailscale.
    /// Show [`crate::LEGACY_TAILSCALE_HELP`] while this is not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_tailscale: Vec<LegacyPairing>,
}

/// What the host key listener knows about its home relay.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelayHealth {
    pub url: String,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerLinkAction {
    WorkerLinks,
    AddWorkerLink {
        address: String,
        code: String,
    },
    /// Link a host that is waiting in a pairing window on the other machine.
    AddWorkerLinkWindow {
        origin: String,
    },
    LinkPairedHost {
        host: String,
    },
    RemoveWorkerLink {
        host: String,
    },
}
// Remote access, invitations and terminal grants have a private, same-user administration socket.
pub fn request(state_dir: &Path, req: &Request) -> io::Result<Reply> {
    exchange(state_dir, req).map(|(_, reply)| reply)
}

fn exchange(state_dir: &Path, req: &Request) -> io::Result<(UnixStream, Reply)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let path = socket_path(state_dir);
    let dir = std::fs::symlink_metadata(path.parent().expect("socket directory"))?;
    let sock = std::fs::symlink_metadata(&path)?;
    let uid = unsafe { libc::geteuid() };
    if !dir.is_dir()
        || dir.uid() != uid
        || dir.mode() & 0o077 != 0
        || !sock.file_type().is_socket()
        || sock.uid() != uid
        || sock.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Invalid remote administration socket permissions",
        ));
    }
    let mut stream = UnixStream::connect(path)?;
    // Pairing can include several bounded HTTPS exchanges on the remote host.
    stream.set_read_timeout(Some(Duration::from_secs(
        if matches!(req, Request::WorkerLinks { .. }) {
            75
        } else {
            8
        },
    )))?;
    stream.set_write_timeout(Some(Duration::from_secs(4)))?;
    serde_json::to_writer(&mut stream, req)?;
    stream.write_all(b"\n")?;
    let mut line = Vec::new();
    BufReader::new((&mut stream).take(262145)).read_until(b'\n', &mut line)?;
    if line.len() > 262144 || !line.ends_with(b"\n") {
        return Err(io::Error::other("Invalid remote administration reply"));
    }
    let reply: Result<Reply, String> = serde_json::from_slice(&line)?;
    Ok((stream, reply.map_err(io::Error::other)?))
}

/// Accept the usual Crockford base32 substitutions when typing an invitation.
pub use crate::pairing::manual_code;
pub use crate::pairing::{Grants, Role};
