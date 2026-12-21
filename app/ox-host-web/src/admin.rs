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
    /// Show or change the host's own relay. A host of the previous release
    /// refuses this request.
    Relay {
        edit: Option<crate::relay::Edit>,
    },
    /// Show or change whether this host starts at login (`ox host install`).
    /// A host of the previous release refuses this request.
    HostService {
        enabled: Option<bool>,
    },
    Update {
        command: crate::host_updates::Command,
    },
    Status,
    Terminal {
        request: String,
    },
    /// Answer on the host's own key, or stop doing so. This is remote access.
    Iroh {
        enabled: bool,
    },
    /// Make an invitation. `grants` is what its holder may become here.
    /// Build it with [`Request::pair`], which also fills the fields a host of
    /// the previous release reads.
    Pair {
        /// Not sent for a device invitation, which `terminal` and `login`
        /// express to a host of the previous release; that host refuses
        /// this field.
        #[serde(default, skip_serializing_if = "Grants::legacy_device")]
        grants: Grants,
        /// Terminal access. Adds terminal access to `grants`; the only way a
        /// host of the previous release reads it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        terminal: bool,
        /// Ignored. A host of the previous release makes an invitation
        /// redeemable on its key only when it names [`KEY_LOGIN`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    /// The previous release's worker host invitation. Read as an invitation
    /// with [`Request::pair`]'s worker host grants (a device and a worker
    /// link); sent for those grants because that host knows no `grants`.
    WorkerInvitation {
        /// Ignored, as for `Pair`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    /// An invitation whose grants include commands for a linked host. A
    /// host of the previous release reads `grants` without `commands`, so it
    /// would narrow such an invitation silently; it refuses this request
    /// instead. Build it with [`Request::pair`].
    HostInvitation {
        grants: Grants,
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
    #[cfg(feature = "client")]
    RoutineAccess {
        id: String,
        before: WorkerGrant,
        enabled: bool,
    },
    /// Turn a host link's command grant on or off. Off ends its open shells.
    /// A host of the previous release refuses this request.
    #[cfg(feature = "client")]
    CommandAccess {
        id: String,
        before: WorkerGrant,
        enabled: bool,
    },
    /// Open a window in which a device may ask to pair without an
    /// invitation code. Each request waits for the operator's decision.
    /// Build it with [`Request::open_window`].
    OpenWindow {
        /// Ignored. A host of the previous release opens the window on its
        /// key only when it names [`KEY_LOGIN`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    CloseWindow,
    ApprovePending {
        id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        terminal: bool,
    },
    DenyPending {
        id: String,
    },
    RenameDevice {
        id: String,
        label: String,
    },
    DismissLegacyPairing {
        id: String,
    },
    Revoke {
        id: String,
    },
    TerminalGrant {
        id: String,
        enabled: bool,
    },
    /// Require explicit command review before starting paired remote terminals.
    ConfirmTerminalStart {
        enabled: bool,
    },
    /// Configure inactivity expiry for paired operator devices (`Some(days)` or `None` for never).
    PairingExpiry {
        days: Option<u32>,
    },
}

/// The login a host of the previous release records for everything that
/// arrives on its key (`iroh_link::LOGIN`). Its administration socket makes
/// an invitation or a window for the key only when the request names it.
pub const KEY_LOGIN: &str = "ox-iroh";

/// What an invitation for another OX host's worker link grants: a device
/// too, so the same invitation also pairs that machine's desktop.
pub const WORKER_HOST: Grants = Grants {
    device: true,
    terminal: false,
    worker: true,
    commands: false,
};

/// What an invitation for another OX host grants: a device, so the same
/// invitation also pairs that machine's desktop, and a link with workers,
/// commands or both. `None` when it would grant neither.
pub fn host_invitation(workers: bool, commands: bool) -> Option<Grants> {
    (workers || commands).then_some(Grants {
        device: true,
        terminal: false,
        worker: workers,
        commands,
    })
}

impl Request {
    /// An invitation that grants `grants`, in the shape both this release and
    /// the previous one read when they can express it.
    pub fn pair(grants: Grants) -> Self {
        let login = Some(KEY_LOGIN.to_owned());
        if grants == WORKER_HOST {
            return Self::WorkerInvitation { login };
        }
        if grants.commands {
            return Self::HostInvitation { grants };
        }
        Self::Pair {
            grants,
            terminal: grants.legacy_device() && grants.terminal,
            login,
        }
    }
    /// A pairing window on the host key, for this release or the previous one.
    pub fn open_window() -> Self {
        Self::OpenWindow {
            login: Some(KEY_LOGIN.to_owned()),
        }
    }
}

#[cfg(feature = "client")]
pub use crate::devices::WorkerGrant;
pub use crate::devices::{Device, DeviceClass, LegacyPairing};

#[derive(Serialize, Deserialize)]
pub struct Pairing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_code: Option<String>,
    pub url: String,
    pub qr_svg: String,
    /// Branded presentation for clients that understand the new link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<PairingShare>,
    pub expires_at: i64,
    /// What the invitation lets its holder become on this host.
    #[serde(default)]
    pub grants: Grants,
}

#[derive(Serialize, Deserialize)]
pub struct PairingShare {
    pub url: String,
    pub qr_svg: String,
}

impl Pairing {
    pub fn sharing_url(&self) -> &str {
        self.share.as_ref().map_or(&self.url, |share| &share.url)
    }

    /// Select the branded link and its matching QR in an updated sharing UI.
    pub fn prefer_sharing_link(&mut self) {
        if let Some(share) = self.share.take() {
            self.url = share.url;
            self.qr_svg = share.qr_svg;
        }
    }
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
#[serde(from = "PendingPairWire")]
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

/// [`PendingPair`] as read. A host of the previous release sends no `role`;
/// its `class` names it, `host` being a worker link.
#[derive(Deserialize)]
struct PendingPairWire {
    id: String,
    label: String,
    #[serde(default)]
    login: String,
    class: DeviceClass,
    #[serde(default)]
    role: Option<Role>,
    expires_at: i64,
    #[serde(default)]
    approved: bool,
}
impl From<PendingPairWire> for PendingPair {
    fn from(w: PendingPairWire) -> Self {
        let role = w.role.unwrap_or(if w.class == DeviceClass::Host {
            Role::Worker
        } else {
            Role::Device
        });
        Self {
            id: w.id,
            label: w.label,
            login: w.login,
            class: w.class,
            role,
            expires_at: w.expires_at,
            approved: w.approved,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<crate::host_profile::HostProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_service: Option<crate::push_service::PushService>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<crate::host_updates::Status>,
    /// The host's relay setting and its vouches. Absent from a host of the
    /// previous release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<crate::relay::Status>,
    /// Whether this host's login service (`ox host install`) is installed.
    /// Absent from a host of the previous release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_service: Option<crate::host_service::Status>,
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
    /// Opt-in guardrail: require a preview confirmation before starting paired
    /// remote terminals. Off by default once a device holds terminal access.
    #[serde(default)]
    pub confirm_terminal_start: bool,
    /// Inactivity expiry for paired operator devices in days (`Some(30)` by default,
    /// `None` when disabled by the operator).
    #[serde(default = "default_pairing_expiry_days")]
    pub pairing_expiry_days: Option<u32>,
}

pub fn default_pairing_expiry_days() -> Option<u32> {
    Some(30)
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
    EditHostPause {
        id: String,
        before: Option<crate::devices::HostPause>,
        length: Option<crate::devices::PauseLength>,
    },
    ProjectCheckChoices,
    EditProjectCheck {
        id: String,
        before: Option<crate::devices::ProjectCheck>,
        project: Option<std::path::PathBuf>,
    },
    EditHostCleanup {
        id: String,
        before: bool,
        enabled: bool,
    },
    EditHostUse {
        id: String,
        before: crate::devices::HostUse,
        after: crate::devices::HostUse,
    },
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
        } else if matches!(req, Request::HostService { .. }) {
            35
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
    Ok((stream, reply.map_err(io::Error::other)?.normalized()))
}

impl Reply {
    /// Remote access is on exactly while the host reports its key address. A
    /// host service of the previous release sets `enabled` from its Tailscale
    /// listener instead, so every reader takes it from `iroh`.
    pub fn normalized(mut self) -> Self {
        self.enabled = self.iroh.is_some();
        self
    }
}

/// Accept the usual Crockford base32 substitutions when typing an invitation.
pub use crate::pairing::manual_code;
pub use crate::pairing::{Grants, Role};

#[cfg(test)]
mod previous_release_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remote_access_follows_the_key_address_not_the_old_enabled_flag() {
        let reply = |enabled: bool, iroh: Option<&str>| -> Reply {
            serde_json::from_value(json!({
                "enabled": enabled, "origin": null, "iroh": iroh, "port": 8443,
                "devices": [], "pairing": null
            }))
            .unwrap()
        };
        let key = format!("iroh://{}", "a".repeat(64));
        // Previous release: key on, Tailscale off.
        assert!(reply(false, Some(&key)).normalized().enabled);
        // Previous release: Tailscale on, key off.
        assert!(!reply(true, None).normalized().enabled);
    }

    #[test]
    fn device_details_are_optional_in_both_directions() {
        #[derive(Deserialize)]
        struct OldDevice {
            class: DeviceClass,
            id: String,
            label: String,
            login: String,
            last_used: i64,
            terminal: bool,
        }
        let old = json!({"class":"phone", "id":"device", "label":"Pocket", "login":KEY_LOGIN, "last_used":123, "terminal":true});
        let mut read: Device = serde_json::from_value(old).unwrap();
        assert_eq!(read.paired_at, None);
        assert_eq!(read.client, crate::devices::ClientIdentity::default());
        assert!(!read.push_alerts);
        read.paired_at = Some(100);
        read.client = crate::devices::ClientIdentity::new(Some("iOS"), Some("1.2.3"));
        read.push_alerts = true;
        let wire = serde_json::to_value(&read).unwrap();
        let previous: OldDevice = serde_json::from_value(wire).unwrap();
        assert_eq!(previous.class, read.class);
        assert_eq!(previous.id, read.id);
        assert_eq!(previous.label, read.label);
        assert_eq!(previous.login, read.login);
        assert_eq!(previous.last_used, read.last_used);
        assert!(previous.terminal);
    }

    /// The previous release's administration requests, as far as invitations
    /// and windows go.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    enum OldRequest {
        Pair {
            #[serde(default)]
            login: Option<String>,
            #[serde(default)]
            terminal: bool,
        },
        WorkerInvitation {
            #[serde(default)]
            login: Option<String>,
        },
        OpenWindow {
            #[serde(default)]
            login: Option<String>,
        },
    }

    fn old(request: Request) -> OldRequest {
        serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap()
    }

    #[cfg(feature = "client")]
    #[test]
    fn the_key_login_is_the_one_the_previous_release_records() {
        assert_eq!(KEY_LOGIN, crate::iroh_link::LOGIN);
    }

    #[test]
    fn a_host_of_the_previous_release_reads_invitations_and_windows_for_its_key() {
        let login = Some(KEY_LOGIN.to_owned());
        assert_eq!(
            old(Request::pair(Grants::DEVICE)),
            OldRequest::Pair {
                login: login.clone(),
                terminal: false
            }
        );
        let terminal = Grants {
            terminal: true,
            ..Grants::DEVICE
        };
        assert_eq!(
            old(Request::pair(terminal)),
            OldRequest::Pair {
                login: login.clone(),
                terminal: true
            }
        );
        assert_eq!(
            old(Request::pair(WORKER_HOST)),
            OldRequest::WorkerInvitation {
                login: login.clone()
            }
        );
        assert_eq!(
            old(Request::open_window()),
            OldRequest::OpenWindow { login }
        );
        // Grants it cannot express are refused there, not narrowed.
        let worker_only = Grants {
            worker: true,
            ..Grants::NONE
        };
        let sent = serde_json::to_value(Request::pair(worker_only)).unwrap();
        assert!(serde_json::from_value::<OldRequest>(sent).is_err());
    }

    #[test]
    fn this_release_reads_its_own_and_the_previous_releases_invitation_requests() {
        let grants = |request: Request| match request {
            Request::Pair {
                grants, terminal, ..
            } => Grants {
                terminal: grants.terminal || terminal,
                ..grants
            },
            Request::WorkerInvitation { .. } => WORKER_HOST,
            _ => panic!("not an invitation"),
        };
        let read = |v: serde_json::Value| serde_json::from_value::<Request>(v).unwrap();
        for sent in [
            Grants::DEVICE,
            Grants {
                terminal: true,
                ..Grants::DEVICE
            },
            WORKER_HOST,
            Grants {
                worker: true,
                ..Grants::NONE
            },
        ] {
            let wire = serde_json::to_value(Request::pair(sent)).unwrap();
            assert_eq!(grants(read(wire)), sent);
        }
        // A desktop of the previous release names a login.
        let old = read(json!({"type":"pair","login":"me@example.test","terminal":true}));
        assert!(grants(old).terminal);
        assert!(matches!(
            read(json!({"type":"open_window","login":"me@example.test"})),
            Request::OpenWindow { .. }
        ));
        assert!(matches!(
            read(json!({"type":"open_window"})),
            Request::OpenWindow { .. }
        ));
        assert_eq!(
            grants(read(json!({"type":"worker_invitation"}))),
            WORKER_HOST
        );
    }

    /// The current release's invitation requests: it reads `grants`, but
    /// without `commands`, and ignores fields of `grants` it does not know.
    #[derive(Debug, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    enum GrantsRelease {
        Pair {
            #[serde(default)]
            #[allow(dead_code)]
            grants: GrantsReleaseGrants,
            #[serde(default)]
            #[allow(dead_code)]
            terminal: bool,
            #[serde(default)]
            #[allow(dead_code)]
            login: Option<String>,
        },
        WorkerInvitation {
            #[serde(default)]
            #[allow(dead_code)]
            login: Option<String>,
        },
    }
    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    #[allow(dead_code)]
    struct GrantsReleaseGrants {
        device: bool,
        terminal: bool,
        worker: bool,
    }

    #[test]
    fn a_host_that_knows_no_commands_refuses_an_invitation_with_them() {
        let read = |request: Request| {
            serde_json::from_value::<GrantsRelease>(serde_json::to_value(request).unwrap())
        };
        // What it can express still reads there.
        assert!(read(Request::pair(Grants::DEVICE)).is_ok());
        assert!(read(Request::pair(WORKER_HOST)).is_ok());
        // Commands, alone or with workers, are refused, never narrowed.
        for (workers, commands) in [(false, true), (true, true)] {
            let grants = host_invitation(workers, commands).unwrap();
            assert!(read(Request::pair(grants)).is_err(), "{grants:?}");
        }
        assert_eq!(host_invitation(false, false), None);
        assert_eq!(host_invitation(true, false), Some(WORKER_HOST));
        // This release reads its own command invitation back whole.
        let grants = host_invitation(false, true).unwrap();
        let wire = serde_json::to_value(Request::pair(grants)).unwrap();
        assert_eq!(wire["type"], "host_invitation");
        match serde_json::from_value::<Request>(wire).unwrap() {
            Request::HostInvitation { grants: read } => assert_eq!(read, grants),
            _ => panic!("not a host invitation"),
        }
    }

    #[test]
    fn grants_without_commands_keep_their_previous_wire_shape() {
        let wire = serde_json::to_value(WORKER_HOST).unwrap();
        assert_eq!(
            wire,
            json!({"device": true, "terminal": false, "worker": true})
        );
        let read: Grants = serde_json::from_value(json!({"device": true})).unwrap();
        assert_eq!(read, Grants::DEVICE);
        // A host link with commands only is valid; terminal access is still
        // a device's alone, and nothing at all is no invitation.
        assert!(host_invitation(false, true).unwrap().valid());
        assert!(
            Grants {
                commands: true,
                ..Grants::NONE
            }
            .valid()
        );
        assert!(
            !Grants {
                commands: true,
                terminal: true,
                ..Grants::NONE
            }
            .valid()
        );
        assert!(Grants::NONE.with(Role::Worker).allows(Role::Worker));
    }

    #[test]
    fn a_waiting_request_from_a_host_of_the_previous_release_still_reads() {
        // The previous release sends no `role`; `class` "host" is a worker link.
        let reply: Reply = serde_json::from_value(json!({
            "enabled": true, "origin": null, "port": 0, "devices": [], "pairing": null,
            "pending": [
                {"id": "a", "label": "Phone", "login": "ox-iroh", "class": "phone", "expires_at": 1},
                {"id": "b", "label": "Studio", "login": "ox-iroh", "class": "host", "expires_at": 1},
            ],
        }))
        .unwrap();
        assert_eq!(reply.pending[0].role, Role::Device);
        assert_eq!(reply.pending[1].role, Role::Worker);
        // And this release's own reply round-trips with its role.
        let sent = serde_json::to_value(&reply.pending[1]).unwrap();
        assert_eq!(sent["role"], "worker");
        let back: PendingPair = serde_json::from_value(sent).unwrap();
        assert_eq!(back.role, Role::Worker);
    }
}
