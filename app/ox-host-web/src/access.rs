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
    },
    DenyPending {
        id: String,
    },
    Revoke(String),
    TerminalGrant(String, bool),
}

pub struct Report {
    pub host: Reply,
}

/// What `ox host pair --worker-host` grants.
pub const WORKER_HOST: Grants = Grants {
    device: true,
    terminal: false,
    worker: true,
};

pub fn status(paths: &ox_host_service::Paths) -> Result<Reply, String> {
    ox_host_service::ensure_running(paths).map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match admin::request(&paths.state_dir, &Request::Status) {
            Ok(mut status) => {
                status.devices.append(&mut status.worker_hosts);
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
    if needs_key && !prior.enabled {
        request(Request::Iroh { enabled: true })?;
    }
    let host = match op {
        Operation::Status => prior,
        Operation::Iroh(enabled) => request(Request::Iroh { enabled })?,
        Operation::Pair(grants) => request(Request::Pair {
            grants,
            terminal: false,
        })?,
        Operation::PairWorker => request(Request::Pair {
            grants: WORKER_HOST,
            terminal: false,
        })?,
        Operation::OpenWindow => request(Request::OpenWindow)?,
        Operation::CloseWindow => request(Request::CloseWindow)?,
        Operation::ApprovePending { id } => request(Request::ApprovePending { id })?,
        Operation::DenyPending { id } => request(Request::DenyPending { id })?,
        Operation::Revoke(id) => request(Request::Revoke { id })?,
        Operation::TerminalGrant(id, enabled) => request(Request::TerminalGrant { id, enabled })?,
    };
    Ok(Report { host })
}
