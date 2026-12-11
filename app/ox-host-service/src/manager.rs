//! Install login startup using the native per-user service manager.
use super::{HostLock, Paths, binary, home, is_running};
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};
const MARKER: &str = "Managed by OX session host";
#[cfg(target_os = "linux")]
const UNIT: &str = "ox-host.service";
#[cfg(target_os = "macos")]
const LABEL: &str = "dev.ox.session-host";
#[cfg(target_os = "linux")]
const MANAGER_NAME: &str = "systemd";
#[cfg(target_os = "macos")]
const MANAGER_NAME: &str = "launchd";

/// Current state of the per-user login service (`ox host install`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginServiceState {
    pub installed: bool,
    pub managed: bool,
    pub manager: &'static str,
    pub detail: Option<String>,
    /// True when disabling removed the login service definition and the native
    /// service manager still has an active/loaded job that will be stopped.
    pub stopping: bool,
}

static STOP_GENERATION: AtomicU64 = AtomicU64::new(0);

enum ServiceFile {
    Missing,
    Owned(String),
    UserManaged,
}

fn unit_path() -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok(super::absolute_env("XDG_CONFIG_HOME")
            .unwrap_or(home()?.join(".config"))
            .join("systemd/user")
            .join(UNIT))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(home()?
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")))
    }
}
pub(super) fn installed() -> io::Result<bool> {
    Ok(owned_contents(&unit_path()?)?.is_some())
}

// launchctl kickstart can wait out launchd's default 10s ThrottleInterval
// after a rapid restart, and systemctl stop/disable --now waits for graceful
// shutdown. Keep a 30s upper bound so stuck managers still fail cleanly.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_TIMEOUT: Duration = Duration::from_secs(3);

fn run(tool: &str, args: &[&OsStr]) -> io::Result<()> {
    run_bounded(tool, args, COMMAND_TIMEOUT)
}

fn run_status_bounded(
    tool: &str,
    args: &[&OsStr],
    timeout: Duration,
    capture_stderr: bool,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let mut cmd = Command::new(tool);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null());
    if capture_stderr {
        cmd.stderr(Stdio::piped());
    } else {
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn()?;
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(reader) = stderr_reader {
                    let _ = reader.join();
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{tool} did not finish within {}s", timeout.as_secs()),
                ));
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Ok((status, stderr))
}

fn run_bounded(tool: &str, args: &[&OsStr], timeout: Duration) -> io::Result<()> {
    let (status, stderr) = run_status_bounded(tool, args, timeout, true)?;
    if status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{tool}: {}",
        String::from_utf8_lossy(&stderr).trim()
    )))
}
fn stable_binary() -> io::Result<PathBuf> {
    let selected = binary()?;
    if let Some(store) = super::managed_install::package_store(&selected) {
        return Ok(super::managed_install::active_binary(&store, "ox-host"));
    }
    let real = selected.canonicalize()?;
    Ok(env::var_os("PATH")
        .and_then(|s| {
            env::split_paths(&s)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("ox-host"))
                .find(|p| p.canonicalize().is_ok_and(|v| v == real))
        })
        .unwrap_or(real))
}
fn text(s: &OsStr) -> io::Result<&str> {
    s.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| io::Error::other("Service paths must contain printable UTF-8."))
}
fn environment() -> Vec<(&'static str, std::ffi::OsString)> {
    [
        "PATH",
        "CODEX_HOME",
        "CODEX_SQLITE_HOME",
        "CLAUDE_CONFIG_DIR",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "OX_NO_BACKGROUND_UPDATE",
        "OX_ALLOW_UNLIMITED_SESSION_MESSAGE_RATE",
        "OX_ALLOW_UNLIMITED_SESSION_MESSAGE_QUEUE",
        "OX_SESSION_MESSAGE_MAX_BYTES",
    ]
    .into_iter()
    .filter_map(|key| env::var_os(key).map(|v| (key, v)))
    .collect()
}
#[cfg(any(target_os = "linux", test))]
fn systemd_quote(value: &str, exec: bool) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!(
        "\"{}\"",
        if exec {
            escaped.replace('$', "$$")
        } else {
            escaped
        }
    )
}
#[cfg(any(target_os = "linux", test))]
fn systemd_unit(path: &Path, paths: &Paths) -> io::Result<String> {
    let args = [
        path.as_os_str(),
        "run".as_ref(),
        "--socket".as_ref(),
        paths.socket.as_os_str(),
        "--state-dir".as_ref(),
        paths.state_dir.as_os_str(),
    ];
    let args = args
        .iter()
        .map(|s| text(s).map(|s| systemd_quote(s, true)))
        .collect::<io::Result<Vec<_>>>()?
        .join(" ");
    let mut unit = format!(
        "# {MARKER}\n[Unit]\nDescription=OX session host\n\n[Service]\nType=simple\nExecStart={args}\nRestart=on-failure\nRestartSec=2\n"
    );
    for (key, val) in environment() {
        unit.push_str(&format!(
            "Environment={}\n",
            systemd_quote(&format!("{key}={}", text(&val)?), false)
        ));
    }
    unit.push_str("\n[Install]\nWantedBy=default.target\n");
    Ok(unit)
}
#[cfg(any(target_os = "macos", test))]
fn plist(path: &Path, paths: &Paths) -> io::Result<String> {
    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let mut doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- {MARKER} -->
<plist version="1.0"><dict>
<key>Label</key><string>dev.ox.session-host</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ProgramArguments</key><array>
"#
    );
    for v in [
        path.as_os_str(),
        "run".as_ref(),
        "--socket".as_ref(),
        paths.socket.as_os_str(),
        "--state-dir".as_ref(),
        paths.state_dir.as_os_str(),
    ] {
        doc.push_str(&format!("<string>{}</string>\n", xml(text(v)?)));
    }
    doc.push_str("</array><key>EnvironmentVariables</key><dict>\n");
    for (k, v) in environment() {
        doc.push_str(&format!(
            "<key>{k}</key><string>{}</string>\n",
            xml(text(&v)?)
        ));
    }
    doc.push_str("</dict></dict></plist>\n");
    Ok(doc)
}
#[cfg(target_os = "linux")]
fn service(args: &[&str]) -> io::Result<()> {
    let mut words = vec![OsStr::new("--user")];
    words.extend(args.iter().map(OsStr::new));
    run("systemctl", &words)
}
/// launchd domains to try, in order: the login session's GUI domain, then the
/// per-user background domain, which exists for accounts without a GUI session
/// (SSH, a CI user, before first login).
#[cfg(target_os = "macos")]
fn domains() -> [String; 2] {
    let uid = super::uid();
    [format!("gui/{uid}"), format!("user/{uid}")]
}
#[cfg(target_os = "macos")]
fn loaded(domain: &str) -> io::Result<bool> {
    let target = format!("{domain}/{LABEL}");
    let (status, _) = run_status_bounded(
        "launchctl",
        &[OsStr::new("print"), OsStr::new(&target)],
        COMMAND_TIMEOUT,
        false,
    )?;
    Ok(status.success())
}
/// The domain the agent is loaded in, if any.
#[cfg(target_os = "macos")]
fn loaded_domain() -> io::Result<Option<String>> {
    for domain in domains() {
        if loaded(&domain)? {
            return Ok(Some(domain));
        }
    }
    Ok(None)
}

pub(super) fn start() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        service(&["start", UNIT])
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(domain) = loaded_domain()? {
            let name = format!("{domain}/{LABEL}");
            return run("launchctl", &["kickstart".as_ref(), name.as_ref()]);
        }
        let plist = unit_path()?;
        let mut last = None;
        for domain in domains() {
            let _ = run(
                "launchctl",
                &["enable".as_ref(), format!("{domain}/{LABEL}").as_ref()],
            );
            match run(
                "launchctl",
                &["bootstrap".as_ref(), domain.as_ref(), plist.as_os_str()],
            ) {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        let detail = last.map_or_else(|| "launchctl bootstrap failed".into(), |e| e.to_string());
        Err(io::Error::other(format!(
            "launchd would not start the OX host agent ({detail}). A login agent needs this account's desktop session: run `ox host install` from Terminal in a logged-in desktop session, or start the host with `ox desktop .`."
        )))
    }
}
fn inspect_file(file: &Path) -> io::Result<ServiceFile> {
    match fs::symlink_metadata(file) {
        Ok(m) if !m.is_file() => Err(io::Error::other(format!(
            "Service definition is not a regular file: {}",
            file.display()
        ))),
        Ok(_) => {
            let doc = fs::read_to_string(file)?;
            if doc.lines().take(4).any(|l| l.contains(MARKER)) {
                Ok(ServiceFile::Owned(doc))
            } else {
                Ok(ServiceFile::UserManaged)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ServiceFile::Missing),
        Err(e) => Err(e),
    }
}
fn owned_contents(file: &Path) -> io::Result<Option<String>> {
    match inspect_file(file)? {
        ServiceFile::Owned(doc) => Ok(Some(doc)),
        ServiceFile::Missing => Ok(None),
        ServiceFile::UserManaged => Err(io::Error::other(format!(
            "Service definition is user-managed: {}",
            file.display()
        ))),
    }
}
fn state_at(file: &Path) -> io::Result<LoginServiceState> {
    match inspect_file(file)? {
        ServiceFile::Owned(_) => Ok(LoginServiceState {
            installed: true,
            managed: true,
            manager: MANAGER_NAME,
            detail: None,
            stopping: false,
        }),
        ServiceFile::Missing => Ok(LoginServiceState {
            installed: false,
            managed: true,
            manager: MANAGER_NAME,
            detail: None,
            stopping: false,
        }),
        ServiceFile::UserManaged => Ok(LoginServiceState {
            installed: true,
            managed: false,
            manager: MANAGER_NAME,
            detail: Some(
                "The login service file is user-managed and was not created by OX.".into(),
            ),
            stopping: false,
        }),
    }
}
/// Inspect whether the OX login service is installed and managed by OX.
pub fn login_service_state() -> io::Result<LoginServiceState> {
    state_at(&unit_path()?)
}
/// Older installs without the public launcher on PATH recorded an immutable
/// host path. Preserve the original service arguments and environment.
pub fn refresh_update_service() -> io::Result<()> {
    use super::managed_install::package_store;
    let Some(store) = package_store(&std::env::current_exe()?) else {
        return Ok(());
    };
    let paths = Paths::discover()?;
    paths.prepare()?;
    let _lock = HostLock::acquire_bounded(&paths.state_dir.join("startup.lock"), LOCK_TIMEOUT)?;
    refresh_definition(&unit_path()?, &store, || {
        #[cfg(target_os = "linux")]
        service(&["daemon-reload"])?;
        #[cfg(target_os = "macos")]
        if let Some(domain) = loaded_domain()? {
            run(
                "launchctl",
                &["bootout".as_ref(), format!("{domain}/{LABEL}").as_ref()],
            )?;
        }
        Ok(())
    })
}

fn refresh_definition(
    file: &Path,
    store: &Path,
    reload: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    use super::managed_install::{BIN_DIR, active_binary};
    let Some(content) = owned_contents(file)? else {
        return Ok(());
    };
    let executable = |path: &Path| -> io::Result<String> {
        let value = text(path.as_os_str())?;
        #[cfg(target_os = "linux")]
        return Ok(format!("ExecStart={} ", systemd_quote(value, true)));
        #[cfg(target_os = "macos")]
        return Ok(format!(
            "<key>ProgramArguments</key><array>\n<string>{}</string>",
            value
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        ));
    };
    let stable = executable(&active_binary(store, "ox-host"))?;
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.path().join(".ready").is_file() {
            continue;
        }
        let Ok(old) = executable(&entry.path().join(BIN_DIR).join("ox-host")) else {
            continue;
        };
        if content.contains(&old) {
            let revised = content.replacen(&old, &stable, 1);
            write_definition(file, &revised)?;
            if let Err(error) = reload() {
                // Leave the old definition in place so a retry reloads it again.
                write_definition(file, &content)?;
                return Err(error);
            }
            break;
        }
    }
    Ok(())
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_definition(file: &Path, content: &str) -> io::Result<()> {
    let parent = file.parent().unwrap();
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let (tmp, mut output) = {
        let mut opened = None;
        for _ in 0..64 {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = file.with_extension(format!("tmp-{pid}-{seq}"));
            match fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(out) => {
                    opened = Some((candidate, out));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        opened.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Could not allocate a unique temporary service definition path",
            )
        })?
    };
    let update = (|| {
        output.write_all(content.as_bytes())?;
        output.sync_all()?;
        fs::rename(&tmp, file)
    })();
    if update.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    update
}
fn install_quiet(paths: &Paths, file: &Path) -> io::Result<()> {
    // Cancel any pending post-reply stop from a recent disable in this process.
    STOP_GENERATION.fetch_add(1, Ordering::SeqCst);
    let executable = stable_binary()?;
    #[cfg(target_os = "linux")]
    let content = systemd_unit(&executable, paths)?;
    #[cfg(target_os = "macos")]
    let content = plist(&executable, paths)?;
    let previous = owned_contents(file)?;
    let wrote = previous.as_deref() != Some(&content);
    if wrote {
        write_definition(file, &content)?;
    }
    let rollback = |file: &Path, previous: &Option<String>| {
        if let Some(old) = previous {
            let _ = write_definition(file, old);
        } else {
            let _ = fs::remove_file(file);
        }
    };
    #[cfg(target_os = "linux")]
    {
        if let Err(err) = service(&["daemon-reload"]).and_then(|()| service(&["enable", UNIT])) {
            if wrote {
                rollback(file, &previous);
            }
            return Err(err);
        }
    }
    // Clear any earlier `launchctl disable`, even when a host started on demand
    // is already running, so the agent loads at the next login.
    #[cfg(target_os = "macos")]
    for domain in domains() {
        let name = format!("{domain}/{LABEL}");
        let _ = run("launchctl", &["enable".as_ref(), name.as_ref()]);
    }
    if !is_running(paths)?
        && let Err(err) = start()
    {
        if wrote {
            rollback(file, &previous);
        }
        return Err(err);
    }
    Ok(())
}
fn install(paths: &Paths, file: &Path) -> io::Result<()> {
    install_quiet(paths, file)?;
    println!("Installed OX host login service at {}", file.display());
    Ok(())
}
fn service_loaded() -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        Ok(service(&["is-active", "--quiet", UNIT]).is_ok())
    }
    #[cfg(target_os = "macos")]
    {
        Ok(loaded_domain()?.is_some())
    }
}

fn spawn_detached(tool: &str, args: &[&OsStr]) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(tool);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn stop_loaded_service_detached() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        if service(&["is-active", "--quiet", UNIT]).is_ok() {
            spawn_detached(
                "systemctl",
                &[OsStr::new("--user"), OsStr::new("stop"), OsStr::new(UNIT)],
            )?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(domain) = loaded_domain()? {
            let name = format!("{domain}/{LABEL}");
            spawn_detached("launchctl", &[OsStr::new("bootout"), OsStr::new(&name)])?;
        }
        Ok(())
    }
}

/// Stop and unload an active login service after a short delay so an in-flight
/// RPC/HTTP reply flushes before the service manager sends SIGTERM to `ox-host`.
/// Serialized with `set_login_service` and CLI `install`/`uninstall` through
/// `startup.lock` so a re-enable cannot race with a stale delayed stop.
pub fn schedule_stop_loaded_service(state_dir: PathBuf, delay: Duration) {
    let generation = STOP_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    thread::spawn(move || {
        thread::sleep(delay);
        let Ok(_lock) = HostLock::acquire_bounded(&state_dir.join("startup.lock"), LOCK_TIMEOUT)
        else {
            return;
        };
        if STOP_GENERATION.load(Ordering::SeqCst) == generation && !installed().unwrap_or(true) {
            let _ = stop_loaded_service_detached();
        }
    });
}

fn disable_unit_definition(file: &Path) -> io::Result<()> {
    match inspect_file(file)? {
        ServiceFile::Missing => return Ok(()),
        ServiceFile::UserManaged => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The login service file is user-managed and cannot be removed by OX.",
            ));
        }
        ServiceFile::Owned(_) => {}
    }
    #[cfg(target_os = "linux")]
    {
        service(&["disable", UNIT])?;
        fs::remove_file(file)?;
        // The unit file is already gone and disabled; reload is best-effort.
        let _ = service(&["daemon-reload"]);
    }
    #[cfg(target_os = "macos")]
    {
        // Removing the owned LaunchAgent plist is sufficient so launchd will
        // not load it on future logins, without leaving a persistent
        // `launchctl disable` override behind.
        fs::remove_file(file)?;
    }
    Ok(())
}
/// Enable or disable the per-user login service (`ox host install` / `uninstall`).
///
/// When disabling while the service manager still supervises an active job,
/// `LoginServiceState::stopping` is set to `true` so a host daemon caller can
/// flush its reply and then invoke [`schedule_stop_loaded_service`].
pub fn set_login_service(paths: &Paths, enabled: bool) -> io::Result<LoginServiceState> {
    let unit = unit_path()?;
    paths.prepare()?;
    let _lock = HostLock::acquire_bounded(&paths.state_dir.join("startup.lock"), LOCK_TIMEOUT)?;
    let stopping = if enabled {
        install_quiet(paths, &unit)?;
        false
    } else {
        disable_unit_definition(&unit)?;
        service_loaded().unwrap_or(false)
    };
    let mut state = state_at(&unit)?;
    state.stopping = stopping;
    Ok(state)
}
fn uninstall(file: &Path) -> io::Result<()> {
    if owned_contents(file)?.is_none() {
        #[cfg(target_os = "linux")]
        if service(&["is-active", "--quiet", UNIT]).is_ok() {
            service(&["stop", UNIT])?;
            println!("Removed the OX host login service.");
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(domain) = loaded_domain()? {
            let name = format!("{domain}/{LABEL}");
            run("launchctl", &["bootout".as_ref(), name.as_ref()])?;
            println!("Removed the OX host login service.");
            return Ok(());
        }
        println!("OX host login service is already uninstalled.");
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    service(&["disable", "--now", UNIT])?;
    #[cfg(target_os = "macos")]
    if let Some(domain) = loaded_domain()? {
        let name = format!("{domain}/{LABEL}");
        run("launchctl", &["bootout".as_ref(), name.as_ref()])?;
    }
    fs::remove_file(file)?;
    #[cfg(target_os = "linux")]
    service(&["daemon-reload"])?;
    println!("Removed the OX host login service.");
    Ok(())
}
pub fn manage(action: &str, paths: &Paths) -> io::Result<()> {
    let unit = unit_path()?;
    if action == "status" {
        println!(
            "OX host: {}\nLogin service: {}\nSocket: {}\nState: {}",
            if is_running(paths)? {
                "running"
            } else {
                "stopped"
            },
            if installed()? {
                "installed"
            } else {
                "not installed"
            },
            paths.socket.display(),
            paths.state_dir.display()
        );
        return Ok(());
    }
    paths.prepare()?;
    let _lock = HostLock::acquire_bounded(
        &paths.state_dir.join("startup.lock"),
        super::STARTUP_LOCK_TIMEOUT,
    )?;
    match action {
        "install" => install(paths, &unit),
        "uninstall" => uninstall(&unit),
        _ => Err(io::Error::other("Usage: ox host install|status|uninstall")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Paths, disable_unit_definition, plist, refresh_definition, run_bounded, state_at,
        systemd_unit,
    };
    use std::ffi::OsStr;
    use std::path::Path;
    use std::time::Duration;
    use std::{fs, io};

    #[test]
    fn disable_unit_definition_refuses_user_managed_file_without_modifying_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ox-host.service");
        let custom = "# Custom unit\n[Unit]\nDescription=Mine\n";
        fs::write(&file, custom).unwrap();
        let err = disable_unit_definition(&file).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&file).unwrap(), custom);
    }

    #[test]
    fn run_bounded_times_out_stuck_service_command() {
        let err = run_bounded("sleep", &[OsStr::new("5")], Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn run_status_bounded_returns_nonzero_status_and_enforces_timeout() {
        let (status, _) = super::run_status_bounded(
            "sh",
            &[OsStr::new("-c"), OsStr::new("exit 3")],
            Duration::from_secs(2),
            false,
        )
        .unwrap();
        assert!(!status.success());
        assert_eq!(status.code(), Some(3));

        let err = super::run_status_bounded(
            "sleep",
            &[OsStr::new("5")],
            Duration::from_millis(100),
            false,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn write_definition_uses_unique_temp_files_when_stale_tmp_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ox-host.service");
        let stale = file.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&stale, "stale").unwrap();
        super::write_definition(&file, "first").unwrap();
        super::write_definition(&file, "second").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");
    }

    #[test]
    fn login_service_state_distinguishes_missing_owned_and_user_managed() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ox-host.service");
        let missing = state_at(&file).unwrap();
        assert!(!missing.installed);
        assert!(missing.managed);
        assert!(missing.detail.is_none());

        fs::write(&file, "# Custom unit\n[Unit]\nDescription=Mine\n").unwrap();
        let user = state_at(&file).unwrap();
        assert!(user.installed);
        assert!(!user.managed);
        assert!(user.detail.is_some());

        let paths = Paths {
            socket: tmp.path().join("host.sock"),
            state_dir: tmp.path().join("state"),
        };
        #[cfg(target_os = "linux")]
        let doc = systemd_unit(Path::new("/usr/bin/ox-host"), &paths).unwrap();
        #[cfg(target_os = "macos")]
        let doc = plist(Path::new("/usr/bin/ox-host"), &paths).unwrap();
        fs::write(&file, doc).unwrap();
        let owned = state_at(&file).unwrap();
        assert!(owned.installed);
        assert!(owned.managed);
        assert!(owned.detail.is_none());
    }
    #[test]
    fn update_retries_failed_reload_and_preserves_service_arguments() {
        use super::super::managed_install::{BIN_DIR, active_binary};
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join(".ox-desktop");
        let old = store.join("previous package");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(".ready"), "").unwrap();
        let paths = Paths {
            socket: tmp.path().join("custom socket"),
            state_dir: tmp.path().join("custom state"),
        };
        #[cfg(target_os = "linux")]
        let render = systemd_unit;
        #[cfg(target_os = "macos")]
        let render = plist;
        let original = render(&old.join(BIN_DIR).join("ox-host"), &paths).unwrap();
        let file = tmp.path().join("service");
        fs::write(&file, &original).unwrap();
        assert!(
            refresh_definition(&file, &store, || Err(io::Error::other("reload failed"))).is_err()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        refresh_definition(&file, &store, || Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            render(&active_binary(&store, "ox-host"), &paths).unwrap()
        );
        refresh_definition(&file, &store, || panic!("already migrated")).unwrap();
    }

    #[test]
    fn native_services_encode_literal_program_arguments_without_a_shell() {
        let paths = Paths {
            socket: "/private/One & Two/socket".into(),
            state_dir: "/private/One & Two".into(),
        };
        let binary = Path::new("/Applications/100% $OX & test/ox-host");
        let unit = systemd_unit(binary, &paths).unwrap();
        assert!(unit.contains(r#"ExecStart="/Applications/100%% $$OX & test/ox-host" "run" "--socket" "/private/One & Two/socket""#));
        let agent = plist(binary, &paths).unwrap();
        assert!(agent.contains("<string>/Applications/100% $OX &amp; test/ox-host</string>"));
        assert!(agent.contains("<string>/private/One &amp; Two/socket</string>"));
    }
}
