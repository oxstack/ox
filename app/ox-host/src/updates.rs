//! The host stages the release in the background, takes its normal idle reservation,
//! then execs the verified generation in place. The login service keeps the same PID.
use crate::{engine::Message, rolling::Staged};
use ox_desk_core::host_protocol::{self as wire, Client, Server};
use ox_host_service::{
    Paths,
    managed_install::{active_binary, package_store},
};
use ox_host_web::host_updates::{Controller, Mode, Preferences, UPDATES};
use serde::Deserialize;
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::SyncSender,
    thread,
    time::{Duration, Instant},
};

const IDLE_POLL_BASE: Duration = Duration::from_secs(2);
const IDLE_POLL_MAX: Duration = Duration::from_secs(5);
const RECHECK_WHILE_WAITING: Duration = Duration::from_secs(1800);

pub(crate) enum IdleProbe {
    Reserved(UnixStream),
    Busy(Option<String>),
}

enum CheckOutcome {
    Replaced,
    Done,
    RetrySoon,
}

#[derive(Deserialize)]
struct Candidate {
    version: String,
    digest: String,
    #[serde(default)]
    retire_by: Option<u64>,
}

impl Candidate {
    fn host_binary(&self, store: &Path) -> io::Result<PathBuf> {
        if self.digest.len() != 64 || !self.digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(io::Error::other("Invalid staged release digest"));
        }
        store
            .join(format!("release-{}", self.digest))
            .join(ox_host_service::managed_install::BIN_DIR)
            .join("ox-host")
            .canonicalize()
    }
}

fn retirement_due(mode: Mode, deadline: Option<u64>, now: std::time::SystemTime) -> bool {
    mode == Mode::Automatic
        && deadline.is_some_and(|at| {
            now.duration_since(std::time::UNIX_EPOCH)
                .is_ok_and(|now| now.as_secs() >= at)
        })
}

pub(crate) fn verify_replacement(binary: &Path, state: &Path, version: &str) -> io::Result<()> {
    let output = Command::new(binary)
        .arg("check-update-state")
        .arg("--state-dir")
        .arg(state)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(failure(&output));
    }
    if output.stdout != format!("ready {version}\n").as_bytes() {
        return Err(io::Error::other(
            "The staged host did not confirm the expected release and session state",
        ));
    }
    Ok(())
}

/// The package store this host runs from, and the Desktop state directory whose
/// preferences allow background updates.
struct Install {
    pool: Option<std::sync::Arc<crate::rolling::Pool>>,
    store: PathBuf,
    desktop: PathBuf,
}

impl Install {
    fn background_allowed(&self) -> bool {
        env::var_os("OX_NO_BACKGROUND_UPDATE").is_none()
            && (self.store.join("headless").is_file()
                || ox_desk_core::desktop_behavior::read_in(&self.desktop)
                    .is_ok_and(|s| s.behavior.background_updates))
    }
}

/// `desktop` is the Desktop state directory (`RuntimeConfig::desktop`).
pub fn start(
    paths: Paths,
    desktop: PathBuf,
    tx: SyncSender<Message>,
    pool: Option<std::sync::Arc<crate::rolling::Pool>>,
) -> io::Result<()> {
    let store = env::current_exe().ok().and_then(|p| package_store(&p));
    let controller = Controller::open(
        &paths.state_dir,
        store.as_deref(),
        crate::handover::version(),
    )?;
    UPDATES
        .set(controller)
        .map_err(|_| io::Error::other("Update service already initialized"))?;
    let Some(store) = store else { return Ok(()) };
    let install = Install {
        store,
        desktop,
        pool,
    };
    thread::Builder::new()
        .name("ox-host-updates".into())
        .spawn(move || {
            let controller = UPDATES.get().unwrap();
            let (initial, prefs) = controller.current();
            if !prefs.scheduled
                && !paths
                    .state_dir
                    .join("finish-generation-update.json")
                    .exists()
            {
                controller.wait(initial, Duration::from_secs(60));
            }
            loop {
                let (rev, prefs, immediate) = controller.current_request();
                if let Some(pool) = &install.pool
                    && let Err(e) = pool.finish_forced_update()
                {
                    controller.message(rev, format!("Could not finish the requested update: {e}"));
                    controller.wait(rev, Duration::from_secs(15));
                    continue;
                }
                let mut delay = Duration::from_secs(1800);
                if prefs.scheduled || (prefs.mode != Mode::Manual && install.background_allowed()) {
                    match check(controller, &install, &paths, rev, prefs, immediate, &tx) {
                        Ok(CheckOutcome::Replaced) => break,
                        Ok(CheckOutcome::Done) => (),
                        Ok(CheckOutcome::RetrySoon) => delay = Duration::from_secs(3),
                        Err(e) => {
                            controller.message(rev, format!("Update check failed: {e}"));
                            delay = Duration::from_secs(300);
                        }
                    }
                }
                controller.wait(rev, delay);
            }
        })?;
    Ok(())
}

fn installed_version(binary: &Path) -> Option<String> {
    let out = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    text.trim()
        .strip_prefix("ox-host ")
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn check(
    controller: &Controller,
    install: &Install,
    paths: &Paths,
    rev: u64,
    prefs: Preferences,
    immediate: bool,
    tx: &SyncSender<Message>,
) -> io::Result<CheckOutcome> {
    let pool = install.pool.as_deref();
    controller.message(
        rev,
        format!("Checking the {} channel", prefs.channel.name()),
    );
    let active = active_binary(&install.store, "ox-host");
    let running = env::current_exe()?.canonicalize()?;
    let cli = running.with_file_name("ox");
    let already_switched = active.canonicalize()? != running;
    let pending: Option<Candidate> = if already_switched {
        None
    } else {
        let mut args = vec!["update", "--stage-host-update", prefs.channel.name()];
        if !immediate {
            args.push("--background");
        }
        let out = Command::new(&cli)
            .args(&args)
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(failure(&out));
        }
        if out.stdout == b"busy\n" {
            controller.message(rev, "Waiting for another update to finish".into());
            return Ok(CheckOutcome::RetrySoon);
        }
        serde_json::from_slice(&out.stdout)?
    };
    if pending.is_none() && !already_switched {
        if let Some(pool) = pool
            && (prefs.mode == Mode::Automatic || prefs.scheduled)
            && !pool.converge(
                &running,
                crate::handover::version(),
                immediate,
                prefs.mode == Mode::Automatic,
            )?
        {
            controller.message(
                rev,
                "Waiting for older conversations to finish on the other host release".into(),
            );
            return Ok(CheckOutcome::RetrySoon);
        }
        controller.finish(rev, "Up to date", || Ok(()))?;
        return Ok(CheckOutcome::Done);
    }
    let version = pending
        .as_ref()
        .map(|c| c.version.clone())
        .or_else(|| installed_version(&active))
        .unwrap_or_else(|| "installed release".into());
    if !prefs.scheduled && prefs.mode != Mode::Automatic {
        controller.message(rev, format!("Ready to install {version}"));
        return Ok(CheckOutcome::Done);
    }
    if immediate {
        controller.message(rev, format!("Installing {version} now"));
    } else {
        controller.message(rev, format!("Preparing {version}"));
    }
    let mut retire_by = pending.as_ref().and_then(|c| c.retire_by);
    if let Some(pool) = pool {
        retire_by = Some(pool.deadline("primary", &running, retire_by)?);
    }
    let target = match &pending {
        Some(candidate) => candidate.host_binary(&install.store)?,
        None => active.canonicalize()?,
    };
    if let Some(pool) = pool {
        pool.note_secondary_candidate(&target, retire_by, immediate)?;
    }
    let staged_at = Instant::now();
    let mut retry = IDLE_POLL_BASE;
    let mut error_retry = IDLE_POLL_BASE;
    while controller.is_current(rev) && (prefs.scheduled || install.background_allowed()) {
        if !immediate && staged_at.elapsed() >= RECHECK_WHILE_WAITING {
            return Ok(CheckOutcome::RetrySoon);
        }
        let expired = retirement_due(prefs.mode, retire_by, std::time::SystemTime::now());
        let automatic = prefs.mode == Mode::Automatic;
        let reservation = if immediate || expired {
            // Work that is still running gets the forced path. New conversations
            // already start on the selected release while it finishes.
            match (pool, reserve(paths)) {
                (_, Ok(IdleProbe::Reserved(socket))) => Some(socket),
                (Some(pool), Ok(IdleProbe::Busy(_))) => {
                    if let Err(e) = pool.stage(&target, &version, retire_by, rev, automatic) {
                        ox_host_service::errlog::record(&format!(
                            "Could not serve new conversations on {version}: {e}"
                        ));
                    }
                    None
                }
                _ => None,
            }
        } else {
            match reserve(paths) {
                Ok(IdleProbe::Reserved(socket)) => {
                    error_retry = IDLE_POLL_BASE;
                    Some(socket)
                }
                Ok(IdleProbe::Busy(reason)) => {
                    let staged =
                        pool.map(|pool| pool.stage(&target, &version, retire_by, rev, automatic));
                    error_retry = IDLE_POLL_BASE;
                    let status = match (staged, reason) {
                        (Some(Ok(Staged::Serving)), Some(detail)) => format!(
                            "New conversations use {version}. The previous release finishes its work ({detail})"
                        ),
                        (Some(Ok(Staged::Serving)), None) => format!(
                            "New conversations use {version}. The previous release finishes its work"
                        ),
                        (Some(Ok(Staged::Busy)), _) => format!(
                            "Waiting to install {version}. New conversations use the newest running release until another finishes its work"
                        ),
                        (Some(Ok(Staged::Incompatible)), _) => format!(
                            "Waiting for idle to install {version}, which changes the client protocol"
                        ),
                        (Some(Err(e)), _) => format!(
                            "Waiting for idle to install {version} (could not start it beside this release: {e})"
                        ),
                        (None, Some(detail)) => format!("Waiting to install {version} ({detail})"),
                        (None, None) => format!("Waiting for idle to install {version}"),
                    };
                    let status = match retire_by.filter(|_| prefs.mode == Mode::Automatic) {
                        Some(at) => format!(
                            "{status}. Automatic restart by {}",
                            chrono::DateTime::from_timestamp(
                                i64::try_from(at).unwrap_or(i64::MAX),
                                0
                            )
                            .map_or_else(|| at.to_string(), |d| d.to_rfc2822())
                        ),
                        None => status,
                    };
                    controller.message(rev, status);
                    controller.wait_idle(rev, retry);
                    retry = (retry + Duration::from_secs(1)).min(IDLE_POLL_MAX);
                    continue;
                }
                Err(e) => {
                    controller.message(
                        rev,
                        format!("Waiting to install {version} (retrying idle check: {e})"),
                    );
                    controller.wait_idle(rev, error_retry);
                    error_retry = (error_retry * 2).min(Duration::from_secs(15));
                    continue;
                }
            }
        };
        // A deadline can interrupt work. Prove that the successor understands
        // this host's actual ownership ledger before taking that step. The
        // probe never binds the live endpoint, opens a runtime or writes state.
        if expired {
            verify_replacement(&target, &paths.state_dir, &version)?;
        }
        // A successor that cannot greet the other engine takes its ledger over
        // first, once that engine is idle or its deadline has passed.
        if let Some(pool) = pool
            && !pool.prepare_switch(&target, &version, immediate || expired)?
        {
            drop(reservation);
            controller.message(
                rev,
                format!(
                    "Waiting for conversations on the other release to finish before installing {version}"
                ),
            );
            controller.wait_idle(rev, retry);
            retry = (retry + Duration::from_secs(1)).min(IDLE_POLL_MAX);
            continue;
        }
        // Serialize the actual package switch with operator preference/cancel changes
        // while Command::Status continues serving lock-free snapshots.
        let result = controller.finish(rev, "Restarting on the selected release", || {
            if let Some(candidate) = &pending {
                let out = Command::new(&cli)
                    .args([
                        "update",
                        "--try-select-host-update",
                        &candidate.version,
                        &candidate.digest,
                    ])
                    .stdin(Stdio::null())
                    .output()?;
                if !out.status.success() {
                    return Err(failure(&out));
                }
                if out.stdout == b"busy\n" {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
            }
            if active.canonicalize()? != target {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "The selected release changed",
                ));
            }
            Ok(())
        });
        match result {
            Ok(Some(())) => {
                tx.send(Message::Replace(target.clone(), reservation))
                    .map_err(|_| io::Error::other("Host stopped"))?;
                return Ok(CheckOutcome::Replaced);
            }
            Ok(None) => {
                drop(reservation);
                if let Some(pool) = pool {
                    pool.abandon_switch();
                }
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                drop(reservation);
                if let Some(pool) = pool {
                    pool.abandon_switch();
                }
                controller.message(
                    rev,
                    format!("Waiting for another update before installing {version}"),
                );
                controller.wait_idle(rev, IDLE_POLL_BASE);
            }
            Err(e) => {
                drop(reservation);
                if let Some(pool) = pool {
                    pool.abandon_switch();
                }
                return Err(e);
            }
        }
    }
    Ok(CheckOutcome::Done)
}
fn failure(out: &std::process::Output) -> io::Error {
    let detail = String::from_utf8_lossy(&out.stderr);
    io::Error::other(if detail.trim().is_empty() {
        format!("Updater exited with {}", out.status)
    } else {
        detail.trim().chars().take(500).collect()
    })
}
pub(crate) fn reserve(paths: &Paths) -> io::Result<IdleProbe> {
    let mut socket = UnixStream::connect(&paths.socket)?;
    crate::transport::same_user(&socket)?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    fn exchange(socket: &mut UnixStream, frame: &Client) -> io::Result<Server> {
        serde_json::to_writer(&mut *socket, frame)?;
        socket.write_all(b"\n")?;
        let mut bytes = Vec::new();
        BufReader::new(socket.take(8 * 1024 * 1024)).read_until(b'\n', &mut bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    if !matches!(exchange(&mut socket,&Client::Hello{version:wire::VERSION})?,Server::Hello{capabilities,..} if capabilities.iter().any(|c|c==wire::IDLE_UPDATE))
    {
        return Err(io::Error::other("Host cannot reserve an idle update"));
    }
    match exchange(&mut socket, &Client::ReserveIdleUpdate)? {
        Server::IdleUpdate { ready: true, .. } => Ok(IdleProbe::Reserved(socket)),
        Server::IdleUpdate { ready: false, busy } => Ok(IdleProbe::Busy(busy)),
        _ => Err(io::Error::other("Host could not confirm its idle state")),
    }
}
pub fn cli(paths: &Paths, args: &[String]) -> io::Result<()> {
    use ox_host_web::{
        access, admin,
        host_updates::{Channel, Command, Mode},
    };
    let action = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["-h" | "--help"] => {
            println!(
                "Usage: ox host update [status|now|when-idle|automatic|download|manual|stable|dev|cancel]"
            );
            return Ok(());
        }
        [] | ["when-idle"] => Command::UpdateWhenIdle,
        ["now"] => Command::UpdateNow,
        ["status"] => Command::Status,
        ["cancel"] => Command::Cancel,
        ["automatic"] => Command::SetMode {
            mode: Mode::Automatic,
        },
        ["manual"] => Command::SetMode { mode: Mode::Manual },
        ["download"] => Command::SetMode {
            mode: Mode::Download,
        },
        ["stable"] => Command::SetChannel {
            channel: Channel::Stable,
        },
        ["dev"] => Command::SetChannel {
            channel: Channel::Dev,
        },
        _ => {
            return Err(io::Error::other(
                "Usage: ox host update [status|now|when-idle|automatic|download|manual|stable|dev|cancel]",
            ));
        }
    };
    access::status(paths).map_err(io::Error::other)?;
    let s = admin::request(
        &paths.state_dir,
        &admin::Request::Update { command: action },
    )?
    .update
    .ok_or_else(|| io::Error::other("Update the host to configure updates"))?;
    println!(
        "OX {} · {} · {:?}\n{}",
        s.installed,
        s.channel.name(),
        s.mode,
        s.message
    );
    Ok(())
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    #[test]
    fn only_automatic_installs_can_retire_a_busy_host_at_the_deadline() {
        let at = |seconds| std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        assert!(!retirement_due(Mode::Automatic, Some(100), at(99)));
        assert!(retirement_due(Mode::Automatic, Some(100), at(100)));
        assert!(retirement_due(Mode::Automatic, Some(100), at(500)));
        assert!(!retirement_due(Mode::Automatic, None, at(500)));
        for mode in [Mode::Manual, Mode::Download] {
            assert!(!retirement_due(mode, Some(100), at(500)));
        }
    }

    #[test]
    fn a_failed_or_wrong_version_probe_cannot_force_retirement() {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join("candidate");
        for (script, ok) in [
            ("#!/bin/sh\nexit 1\n", false),
            ("#!/bin/sh\necho 'ready 2.0.1'\n", false),
            (
                r#"#!/bin/sh
test "$1" = check-update-state && test "$2" = --state-dir && test -d "$3" && echo 'ready 2.0.0'
"#,
                true,
            ),
        ] {
            crate::executable::write(&host, script);
            assert_eq!(verify_replacement(&host, tmp.path(), "2.0.0").is_ok(), ok);
        }
    }
}
