//! Remote access by the host's own key, administered over the same-user socket.
use crate::admin::{self, Grants, Reply, Request};
use std::{
    thread,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub enum Operation {
    Status,
    /// Answer on the host key, or stop. This is remote access on or off.
    Iroh(bool),
    /// Make an invitation that grants exactly `grants`.
    Pair(Grants),
    /// An invitation for another OX host to launch workers here. It grants a
    /// device too, so the same invitation also pairs that machine's desktop.
    PairWorker,
    /// Let any device that reaches this host ask to pair for five minutes,
    /// instead of carrying an invitation to it.
    OpenWindow,
    CloseWindow,
    /// Accept a device that asked to pair through a window, in the role it
    /// asked for.
    ApprovePending {
        id: String,
        terminal: bool,
    },
    DenyPending {
        id: String,
    },
    Revoke(String),
    RenameDevice(String, String),
    DismissLegacyPairing(String),
    TerminalGrant(String, bool),
    ConfirmTerminalStart(bool),
    PairingExpiry(Option<u32>),
    /// Use the OX relay or the public ones. An own relay is set with
    /// `ox host relay set`, which reads its operator token.
    Relay(crate::relay::Choice),
    /// Configure the host's own relay directly.
    RelayEdit(crate::relay::Edit),
    /// Install or disable the per-user login service (`ox host install`)
    /// without stopping the running host.
    HostService(bool),
}

pub struct Report {
    pub host: Reply,
}

/// Shown when this machine's host service predates the command grant.
pub const OLDER_HOST_COMMANDS: &str = "This host's OX service does not know command grants yet, so it made no invitation. Update OX on this host and try again.";

/// What `ox host pair --worker-host` grants.
pub use crate::admin::WORKER_HOST;

pub fn status(paths: &ox_host_service::Paths) -> Result<Reply, String> {
    ox_host_service::ensure_running(paths).map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match admin::request(&paths.state_dir, &Request::Status) {
            Ok(mut status) => {
                status.devices.append(&mut status.worker_hosts);
                crate::devices::sort_by_last_used(&mut status.devices);
                return Ok(status);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && Instant::now() < until =>
            {
                thread::sleep(Duration::from_millis(25))
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn run(paths: &ox_host_service::Paths, op: Operation) -> Result<Report, String> {
    let request = |r: Request| admin::request(&paths.state_dir, &r).map_err(|e| e.to_string());
    let prior = status(paths)?;
    // An invitation or a window is redeemed on the host key, so asking for
    // one turns remote access on first.
    let needs_key = matches!(
        op,
        Operation::Pair(_) | Operation::PairWorker | Operation::OpenWindow
    );
    // `iroh`, not `enabled`: a host service of the previous release sets
    // `enabled` from its Tailscale listener even while its key is off.
    if needs_key && prior.iroh.is_none() {
        request(Request::Iroh { enabled: true })?;
    }
    let mut host = match op {
        Operation::Status => return Ok(Report { host: prior }),
        Operation::Iroh(enabled) => request(Request::Iroh { enabled })?,
        Operation::Pair(grants) => request(Request::pair(grants)).map_err(|error| {
            // A host from before the command grant refuses the request
            // rather than make an invitation without commands.
            if grants.commands && error.contains("host_invitation") {
                OLDER_HOST_COMMANDS.to_owned()
            } else {
                error
            }
        })?,
        Operation::PairWorker => request(Request::pair(WORKER_HOST))?,
        Operation::OpenWindow => request(Request::open_window())?,
        Operation::CloseWindow => request(Request::CloseWindow)?,
        Operation::ApprovePending { id, terminal } => {
            request(Request::ApprovePending { id, terminal })?
        }
        Operation::DenyPending { id } => request(Request::DenyPending { id })?,
        Operation::RenameDevice(id, label) => request(Request::RenameDevice { id, label })?,
        Operation::DismissLegacyPairing(id) => request(Request::DismissLegacyPairing { id })?,
        Operation::Revoke(id) => request(Request::Revoke { id })?,
        Operation::TerminalGrant(id, enabled) => request(Request::TerminalGrant { id, enabled })?,
        Operation::ConfirmTerminalStart(enabled) => {
            request(Request::ConfirmTerminalStart { enabled })?
        }
        Operation::PairingExpiry(days) => request(Request::PairingExpiry { days })?,
        Operation::Relay(choice) => request(Request::Relay {
            edit: Some(crate::relay::Edit::Use { choice }),
        })?,
        Operation::RelayEdit(edit) => request(Request::Relay { edit: Some(edit) })?,
        Operation::HostService(enabled) => {
            let applied = request(Request::HostService {
                enabled: Some(enabled),
            })?;
            if applied
                .host_service
                .as_ref()
                .is_some_and(|status| status.stopping)
            {
                let mut full = prior;
                full.host_service = applied.host_service;
                full
            } else {
                let mut full = request(Request::Status)?;
                if full.host_service.is_none() {
                    full.host_service = applied.host_service;
                }
                full
            }
        }
    };
    host.devices.append(&mut host.worker_hosts);
    crate::devices::sort_by_last_used(&mut host.devices);
    Ok(Report { host })
}
