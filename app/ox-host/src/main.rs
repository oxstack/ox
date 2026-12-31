#[path = "../../../src/acp_profiles.rs"]
mod acp_profiles;
mod action_journal;
mod attachments;
mod claude_processes;
mod control;
mod doctor;
mod durable;
mod engine;
#[cfg(test)]
#[path = "../../../tests/common/executable.rs"]
mod executable;
mod handover;
mod identity;
mod lease;
mod move_archive;
mod move_bundle;
mod move_ledger;
mod move_target;
mod move_writer;
mod pairing;
mod policy;
mod project_workers;
mod projects;
mod receipts;
mod replay;
mod repo_config;
mod resources;
mod rolling;
mod routines;
mod runtime;
mod scratch;
mod subproc;
mod swap;
mod transcript_index;
mod transport;
mod update_startup;
mod updates;
mod worker_notices;
#[path = "../../../src/worker_placement.rs"]
mod worker_placement;
mod workers;
mod workspace_files;
mod worktrees;
mod yolo;

use engine::{Engine, Message};
use ox_host_service::{Paths, SocketGuard};
use std::{
    env,
    io::{self, Read},
    os::unix::{io::AsRawFd, net::UnixStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicI32, Ordering},
        mpsc,
    },
    thread,
};

static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);
/// SIGINT or SIGTERM arrived: the host stops, even if an update was ready to
/// replace it while the other engine stopped.
static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
extern "C" fn stop_signal(signal: libc::c_int) {
    // write is async-signal-safe. The reader wakes the event-driven actor.
    unsafe {
        libc::write(
            SIGNAL_FD.load(Ordering::Relaxed),
            [signal as u8].as_ptr().cast(),
            1,
        );
    }
}
fn report_staged_update() {
    use ox_host_service::managed_install::{active_binary, package_store};
    let Some(store) = env::current_exe().ok().and_then(|p| package_store(&p)) else {
        return;
    };
    if !store.join("pending.json").is_file() {
        return;
    }
    let reply = std::process::Command::new(active_binary(&store, "ox"))
        .args(["update", "--status", "--json"])
        .output();
    if let Ok(output) = reply
        && output.status.success()
        && let Ok(status) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && let Some(version) = status["staged"].as_str()
    {
        println!("OX {version} is downloaded. Run ox update to install it.");
    }
}

fn run(paths: Paths) -> io::Result<()> {
    run_engine(paths, None)
}

fn run_engine(paths: Paths, host_dir: Option<PathBuf>) -> io::Result<()> {
    ox_host_service::configure_allocator();
    let guard = SocketGuard::bind(&paths)?;
    let mut attempt = update_startup::Attempt::read(&paths.state_dir, &env::current_exe()?)?;
    let result = match attempt.as_mut() {
        Some(record) => record.begin(&paths.state_dir),
        None => Ok(()),
    }
    .and_then(|()| serve(&paths, &guard, &mut attempt, host_dir.as_deref()));
    let (next, rollback) = match result {
        Ok(None) => return Ok(()),
        Ok(Some(binary)) => {
            let record =
                update_startup::Attempt::record(&paths.state_dir, &env::current_exe()?, &binary)?;
            (binary, record)
        }
        Err(error) => match attempt {
            Some(record) => (record.rollback(&error)?, None),
            None => return Err(error),
        },
    };
    drop(guard);
    let error = update_startup::launch(&next, &paths);
    match rollback {
        Some(record) => {
            let previous = record.rollback(&error)?;
            Err(update_startup::launch(&previous, &paths))
        }
        None => Err(error),
    }
}

fn serve(
    paths: &Paths,
    guard: &SocketGuard,
    attempt: &mut Option<update_startup::Attempt>,
    host_dir: Option<&std::path::Path>,
) -> io::Result<Option<PathBuf>> {
    ox_host_service::errlog::init(&paths.state_dir);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        ox_host_service::errlog::record(&format!("panic: {info}"));
        default_hook(info);
    }));
    let (tx, rx) = mpsc::sync_channel(512);
    let lease = lease::Endpoint::bind(&paths.socket)?;
    // Only the host's own runtime children receive this endpoint. Set it before starting threads.
    unsafe {
        env::set_var("OX_HOST_LIFETIME_SOCKET", &lease.path);
    }
    let runtime = runtime::RuntimeConfig::discover()?;
    if host_dir.is_none()
        && let Err(error) = rolling::absorb_at_startup(paths)
    {
        // The other engine keeps its conversations until the next try.
        ox_host_service::errlog::record(&format!(
            "Could not take over the other host release's conversations: {error}"
        ));
    }
    let mut engine = match &host_dir {
        Some(host) => Engine::open_generation(runtime.clone(), &paths.state_dir, host, tx.clone())?,
        None => Engine::open(runtime.clone(), &paths.state_dir, tx.clone())?,
    };
    let (mut signal_input, signal_output) = UnixStream::pair()?;
    signal_output.set_nonblocking(true)?;
    SIGNAL_FD.store(signal_output.as_raw_fd(), Ordering::Relaxed);
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = stop_signal as *const () as usize;
        libc::sigemptyset(&mut act.sa_mask);
        // SIGUSR1 asks for an upgrade drain (see `ox host restart`).
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGUSR1] {
            if libc::sigaction(signal, &act, std::ptr::null_mut()) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let pool = if host_dir.is_none() {
        rolling::Pool::open(paths)?
    } else {
        None
    };
    let stopping_pool = pool.clone();
    if host_dir.is_some() {
        let expected = env::var("OX_SESSION_SUPERVISOR_PID")
            .ok()
            .and_then(|p| p.parse::<i32>().ok())
            .unwrap_or_else(|| unsafe { libc::getppid() });
        let stop = tx.clone();
        thread::Builder::new()
            .name("session-supervisor".into())
            .spawn(move || {
                while expected > 1 && unsafe { libc::getppid() } == expected {
                    thread::sleep(std::time::Duration::from_millis(250));
                }
                let _ = stop.send(Message::Stop);
            })?;
    }
    let signals = tx.clone();
    let drain_bound = paths.state_dir.clone();
    thread::spawn(move || {
        let mut byte = [0];
        while signal_input.read_exact(&mut byte).is_ok() {
            if i32::from(byte[0]) == libc::SIGUSR1 {
                let bound = control::drain_bound(&drain_bound);
                if let Some(pool) = &stopping_pool {
                    pool.drain(bound);
                }
                let _ = signals.send(Message::Drain(bound));
            } else {
                STOPPING.store(true, Ordering::Release);
                if let Some(pool) = &stopping_pool
                    && let Err(error) = pool.stop()
                {
                    eprintln!("Could not stop session host generation: {error}");
                }
                let _ = signals.send(Message::Stop);
                break;
            }
        }
    });
    if host_dir.is_none() {
        updates::start(
            paths.clone(),
            runtime.desktop.clone(),
            tx.clone(),
            pool.clone(),
        )?;
        if let Some(pool) = &pool {
            pool.watch(paths.clone(), tx.clone())?;
        }
    }
    let peers = lease::Peers::open(&lease.path, pool.clone(), host_dir, &paths.socket);
    lease.listen(tx.clone(), runtime, peers)?;
    let jobs = tx.clone();
    let flush_pool = pool.clone();
    let listener = guard.listener.try_clone()?;

    thread::spawn(move || {
        for (id, next) in listener.incoming().enumerate() {
            match next {
                Ok(stream) => {
                    let _ = match &pool {
                        Some(pool) => pool.attach(stream, id as u64, tx.clone()),
                        None => transport::attach(stream, id as u64, tx.clone()),
                    };
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    if host_dir.is_none() {
        let web_paths = paths.clone();
        let moves = engine.move_receiver();
        thread::spawn(move || {
            let dispatch = std::sync::Arc::new(move |job| {
                let (reply, response) = mpsc::sync_channel(1);
                jobs.send(Message::LinkedJob(
                    Box::new(job),
                    engine::Replier::Channel(reply),
                ))
                .map_err(|_| "The target host stopped.".to_owned())?;
                response
                    .recv()
                    .map_err(|_| "The target worker engine stopped.".to_owned())?
            });
            if let Err(e) = ox_host_web::run_with_receivers(
                web_paths.state_dir,
                web_paths.socket,
                Some(dispatch),
                Some(moves),
            ) {
                ox_host_service::errlog::record(&format!("OX remote service: {e}"));
            }
        });
    }
    let result = engine.serve_when_ready(rx, || {
        if attempt.is_some() {
            update_startup::Attempt::ready(&paths.state_dir)?;
            *attempt = None;
        }
        Ok(())
    });
    SIGNAL_FD.store(-1, Ordering::Relaxed);
    if let Err(e) = &result {
        ox_host_service::errlog::record(&format!("stopped: {e}"));
    }
    let next = engine
        .replacement
        .take()
        .filter(|_| !STOPPING.load(Ordering::Acquire));
    drop(engine);
    if let Some(pool) = flush_pool {
        // `ox host restart` waits for both engines' turns.
        pool.finish_drain();
        if next.is_some() {
            pool.flush();
        }
    }
    result?;
    Ok(next)
}
const USAGE: &str = "Usage: ox-host COMMAND [--socket PATH] [--state-dir PATH] [ARGS]
  run                       serve sessions (what the login service runs)
  install                   start the host at login (launchd or systemd user service)
  status                    show whether the host and its login service run
  stop                      stop the host now; running turns are interrupted
  restart [--timeout SECS]  finish running turns (default bound 600s), then start the installed host
  pair [--terminal] [--worker-host] [--commands] [--json]
                            print a QR code, address and code for an invitation by this host's key;
                            --terminal adds terminal access, --worker-host lets another OX host
                            launch workers here with the same invitation, --commands lets its
                            agents run commands here unattended, --json prints JSON output
  pair --window [--json]    wait five minutes for a device with this host's address to ask to pair
  redeem --stdin [--link-host] [--json]
                            redeem a host invitation URL from standard input on this machine
                            (--link-host also links this session host; --json prints JSON receipt)
  iroh [on|off]             show, start or stop remote access by this host's own key
  relay [use ox|public | set URL [--gate ORIGIN] [--token-stdin] | off]
                            show or choose the iroh relay: OX (Helsinki), public, or your own
  update [setting]          install now or when idle, or set automatic, download, manual, stable or dev
  name [NAME]               show or set the name shown to clients
  policy [set POLICY]       show or set the starting mode for this host
  labels [set LABEL…]       show or replace placement labels
  devices                   list paired devices and their IDs
  rename <device> <name>    change the label shown for a paired device
  dismiss-pairing <id>      remove an entry for a dropped Tailscale pairing
  terminal <device> on|off  change a paired device’s terminal grant
  confirm-terminal [on|off] show or require command review before starting paired remote terminals
  pairing-expiry [30d|never]
                            show or set inactivity expiry for paired operator devices (default 30d)
  routine-access <device> on|off
                            grant or revoke routine access for a linked host
  memory-sync [<device> on|off]
                            sync non-local memories with workers, or change a worker link’s memory-sync grant
  moves <device> on|off     change whether a worker link may move sessions to this host
  commands <device> on|off  let a linked host's agents run commands here, or stop them (off ends
                            its open shells; every command is recorded in host-commands.log)
  revoke <device-id>        disconnect a paired device
  pending                   list devices waiting to pair through a window
  approve <request-id> [--terminal]
                            accept one of them, registering the device (--terminal adds terminal access)
  deny <request-id>         refuse it
  doctor [--errors N]       check the host, remote access by its key, paired devices and stock clients
  uninstall [--purge]       remove the login service; --purge also deletes OX host state
                            (session ledger, pairings, push keys). Codex and Claude Code data is never touched.";
fn entry() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let op = args.next().unwrap_or_else(|| "run".into());
    if op == "--version" || op == "-V" {
        println!(
            "ox-host {}",
            option_env!("OX_BUILD_VERSION")
                .filter(|s| !s.is_empty())
                .unwrap_or(env!("CARGO_PKG_VERSION"))
        );
        return Ok(());
    }
    if matches!(op.to_str(), Some("-h" | "--help" | "help")) {
        println!("{USAGE}");
        return Ok(());
    }
    // The local runtime transport uses stdio and inherits the selected project directory.
    // Keep its helper and runner in this host's package generation.
    if op == "--oxa-stdio-v1" && args.next().is_none() {
        use std::os::unix::process::CommandExt;
        let relay = env::current_exe()?.canonicalize()?.with_file_name("ox");
        return Err(std::process::Command::new(relay)
            .arg("--ox-oxa-host-v1")
            .exec());
    }
    // The protocol versions this release's engine accepts. A running host asks a
    // package before it serves conversations from it beside its own engine.
    if op == "protocol-range" && args.len() == 0 {
        use ox_desk_core::host_protocol::{MIN_VERSION, VERSION};
        println!("{MIN_VERSION} {VERSION}");
        return Ok(());
    }
    let mut paths = Paths::discover()?;
    let mut args = args.peekable();
    while let Some(flag) = args.next_if(|a| a == "--socket" || a == "--state-dir") {
        let dest = if flag == "--socket" {
            &mut paths.socket
        } else if flag == "--state-dir" {
            &mut paths.state_dir
        } else {
            return Err(io::Error::other(
                "Expected --socket PATH or --state-dir PATH",
            ));
        };
        *dest = PathBuf::from(
            args.next()
                .ok_or_else(|| io::Error::other("Missing host path"))?,
        );
    }
    let rest: Vec<String> = args
        .by_ref()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if matches!(op.to_str(), Some("status" | "doctor")) {
        report_staged_update();
    }
    match (op.to_str(), rest.as_slice()) {
        (Some("run"), []) => run(paths),
        (Some("session-generation"), []) => {
            let host_dir = paths.state_dir.canonicalize()?;
            let paths = Paths {
                state_dir: host_dir.join("session-generations/secondary"),
                socket: paths.socket,
            };
            run_engine(paths, Some(host_dir))
        }
        (Some("check-update-state"), []) => {
            durable::Ledger::open(&paths.state_dir)?;
            runtime::RuntimeConfig::discover()?;
            println!("ready {}", handover::version());
            Ok(())
        }
        (Some("install"), []) => ox_host_service::manage("install", &paths),
        (Some("status"), []) => {
            ox_host_service::manage("status", &paths)?;
            if ox_host_service::is_running(&paths).unwrap_or(false)
                && let Ok(reply) = ox_host_web::admin::request(
                    &paths.state_dir,
                    &ox_host_web::admin::Request::Status,
                )
            {
                match reply.iroh {
                    Some(origin) => println!("Remote access by host key: {origin}"),
                    None => println!("Remote access: off"),
                }
                for line in pairing::legacy_lines(&reply.legacy_tailscale) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        (Some("install" | "status" | "stop" | "devices"), [flag])
            if matches!(flag.as_str(), "-h" | "--help") =>
        {
            println!("{USAGE}");
            Ok(())
        }
        (Some("uninstall"), []) => ox_host_service::manage("uninstall", &paths),
        (Some("uninstall"), [purge]) if purge == "--purge" => control::purge(&paths),
        (Some("uninstall"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host uninstall [--purge]");
            Ok(())
        }
        (Some("stop"), []) => control::stop(&paths),
        (Some("restart-if-updated"), []) => control::restart_if_updated(&paths),
        (Some("restart"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host restart [--timeout SECS]");
            Ok(())
        }
        (Some("restart"), rest) => control::restart(&paths, control::timeout(rest)?),
        (Some(kind @ ("name" | "labels")), rest) => pairing::profile(&paths, kind, rest),
        (Some("push"), rest) => pairing::push(&paths, rest),
        (Some("relay"), rest) => pairing::relay(&paths, rest),
        (Some("project"), rest) => projects::cli(&paths.state_dir, rest),
        (Some("policy"), rest) => pairing::mode_policy(&paths, rest),
        (Some("update"), rest) => updates::cli(&paths, rest),
        (Some("pair"), rest) => pairing::pair_cli(&paths, rest).map_err(io::Error::other),
        (Some("redeem"), rest) => pairing::redeem_cli(&paths, rest).map_err(io::Error::other),
        (Some("iroh"), rest) => pairing::iroh(&paths, rest).map_err(io::Error::other),
        (Some("devices"), []) => pairing::devices(&paths).map_err(io::Error::other),
        (Some("terminal"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host terminal <device> on|off");
            Ok(())
        }
        (Some("terminal"), [id, setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::terminal(&paths, id, setting == "on").map_err(io::Error::other)
        }
        (Some("confirm-terminal"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host confirm-terminal [on|off]");
            Ok(())
        }
        (Some("confirm-terminal"), []) => {
            pairing::confirm_terminal(&paths, None).map_err(io::Error::other)
        }
        (Some("confirm-terminal"), [setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::confirm_terminal(&paths, Some(setting == "on")).map_err(io::Error::other)
        }
        (Some("pairing-expiry"), rest) => {
            pairing::pairing_expiry(&paths, rest).map_err(io::Error::other)
        }
        (Some("rename"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host rename <device> <name>");
            Ok(())
        }
        (Some("rename"), [id, label]) => {
            pairing::rename(&paths, id, label).map_err(io::Error::other)
        }
        (Some("dismiss-pairing"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host dismiss-pairing <id>");
            Ok(())
        }
        (Some("dismiss-pairing"), [id]) => {
            pairing::dismiss_pairing(&paths, id).map_err(io::Error::other)
        }
        (Some("revoke"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host revoke <device-id>");
            Ok(())
        }
        (Some("revoke"), [id]) => pairing::revoke(&paths, id).map_err(io::Error::other),
        (Some("pending"), []) => pairing::pending(&paths).map_err(io::Error::other),
        (Some("approve"), [flag]) if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host approve <request-id> [--terminal]");
            Ok(())
        }
        (Some("approve"), [id]) => pairing::approve(&paths, id, false).map_err(io::Error::other),
        (Some("approve"), [id, flag]) if flag == "--terminal" => {
            pairing::approve(&paths, id, true).map_err(io::Error::other)
        }
        (Some("approve"), [flag, id]) if flag == "--terminal" => {
            pairing::approve(&paths, id, true).map_err(io::Error::other)
        }
        (Some("deny"), [id]) => pairing::deny(&paths, id).map_err(io::Error::other),
        (Some("doctor"), rest) => doctor::run(&paths, rest),
        (Some("memory-sync"), []) => {
            let host_id = identity::load(&paths.state_dir)?.to_string();
            let results = ox_host_web::memory_sync::sync_all_peers(&paths.state_dir, &host_id)?;
            if results.is_empty() {
                println!("No paired worker hosts configured.");
            } else {
                let mut failures = 0usize;
                for (name, res) in results {
                    match res {
                        Ok(stats) => println!(
                            "{name}: synced (+{} inserted, ~{} updated, {} ignored)",
                            stats.inserted, stats.updated, stats.ignored
                        ),
                        Err(err) => {
                            failures += 1;
                            eprintln!("{name}: sync failed: {err}");
                        }
                    }
                }
                if failures > 0 {
                    return Err(io::Error::other(format!(
                        "{failures} peer(s) failed to synchronize."
                    )));
                }
            }
            Ok(())
        }
        (Some("memory-sync"), [id, setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::memory_sync(&paths, id, setting == "on").map_err(io::Error::other)
        }
        (Some("routine-access"), [id, setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::routine_access(&paths, id, setting == "on").map_err(io::Error::other)
        }
        (Some("moves"), [id, setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::session_moves(&paths, id, setting == "on").map_err(io::Error::other)
        }
        (Some("commands"), [id, setting]) if matches!(setting.as_str(), "on" | "off") => {
            pairing::command_access(&paths, id, setting == "on").map_err(io::Error::other)
        }
        _ => Err(io::Error::other(USAGE)),
    }
}
fn main() -> std::process::ExitCode {
    let _package = ox_host_service::managed_install::hold_generation();
    match entry() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ox-host: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "disposable two-host integration using its own TLS trust store"]
fn linked_parent_fixture() {
    ox_host_web::client::enable_fixture_transport();
    run(Paths {
        socket: env::var_os("OX_HOST_SOCKET").unwrap().into(),
        state_dir: env::var_os("OX_HOST_STATE_DIR").unwrap().into(),
    })
    .unwrap();
}
