//! Bounded, isolated-process-group subprocess runner with non-blocking pipe
//! draining (`O_NONBLOCK` + `libc::poll`) and race-free `WNOWAIT` + `killpg` cleanup.
use std::{
    ffi::{OsStr, OsString},
    io,
    os::{fd::AsRawFd as _, unix::process::CommandExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
struct ProcessState {
    cancelled: bool,
    pgid: Option<libc::pid_t>,
}

/// Thread-safe cancellation handle for an in-flight subprocess group.
pub(crate) struct SubprocControl {
    state: Mutex<ProcessState>,
    wake: Condvar,
}

impl Default for SubprocControl {
    fn default() -> Self {
        Self::new()
    }
}

impl SubprocControl {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(ProcessState::default()),
            wake: Condvar::new(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn cancel(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.cancelled = true;
        if let Some(pgid) = guard.pgid
            && pgid > 0
        {
            unsafe {
                let _ = libc::killpg(pgid, libc::SIGKILL);
            }
        }
        self.wake.notify_all();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancelled
    }
}

pub(crate) enum SubprocCommand {
    Shell(String),
    Argv {
        program: PathBuf,
        args: Vec<OsString>,
    },
}

pub(crate) struct SubprocOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub duration: Duration,
}

#[derive(Debug)]
pub(crate) enum SubprocError {
    Cancelled,
    TimedOut { stdout: Vec<u8>, stderr: Vec<u8> },
    Spawn(String),
}

impl SubprocError {
    pub(crate) fn message(&self, timeout: Duration) -> String {
        match self {
            Self::Cancelled => "Command cancelled.".into(),
            Self::TimedOut { stderr, stdout } => {
                let tail = combined_snippet(stdout, stderr, 512);
                match tail {
                    Some(t) => format!("Command timed out after {}s: {t}", timeout.as_secs()),
                    None => format!("Command timed out after {}s.", timeout.as_secs()),
                }
            }
            Self::Spawn(err) => format!("Failed to start command: {err}"),
        }
    }
}

fn child_exited_unreaped(pid: u32) -> bool {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if rc != 0 {
        return false;
    }
    #[cfg(target_vendor = "apple")]
    let exited_pid = info.si_pid;
    #[cfg(not(target_vendor = "apple"))]
    let exited_pid = unsafe { info.si_pid() };
    exited_pid == pid as libc::pid_t
}

fn set_fd_nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

const DRAIN_TICK_BUDGET: usize = 64 * 1024;

fn drain_nonblocking(
    stream: &mut Option<impl std::io::Read>,
    cap: usize,
    dest: &mut Vec<u8>,
    truncated: &mut bool,
    deadline: Instant,
    control: &SubprocControl,
) {
    let Some(reader) = stream.as_mut() else {
        return;
    };
    let mut drained = 0usize;
    let mut scratch = [0u8; 4096];
    while drained < DRAIN_TICK_BUDGET {
        if control.is_cancelled() || Instant::now() >= deadline {
            break;
        }
        let to_read = scratch.len().min(DRAIN_TICK_BUDGET - drained);
        match reader.read(&mut scratch[..to_read]) {
            Ok(0) => {
                *stream = None;
                break;
            }
            Ok(n) => {
                drained += n;
                if dest.len() < cap {
                    let take = n.min(cap - dest.len());
                    dest.extend_from_slice(&scratch[..take]);
                    if take < n {
                        *truncated = true;
                    }
                } else {
                    *truncated = true;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                *stream = None;
                break;
            }
        }
    }
}

fn drain_remaining(
    stream: &mut Option<impl std::io::Read>,
    cap: usize,
    dest: &mut Vec<u8>,
    truncated: &mut bool,
) {
    let Some(reader) = stream.as_mut() else {
        return;
    };
    let mut scratch = [0u8; 4096];
    while dest.len() < cap {
        let want = scratch.len().min(cap - dest.len());
        match reader.read(&mut scratch[..want]) {
            Ok(0) => {
                *stream = None;
                break;
            }
            Ok(n) => dest.extend_from_slice(&scratch[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                *stream = None;
                break;
            }
        }
    }
    if stream.is_some()
        && let Some(reader) = stream.as_mut()
    {
        let mut probe = [0u8; 1];
        if matches!(reader.read(&mut probe), Ok(1..)) {
            *truncated = true;
        }
    }
}

pub(crate) fn run(
    cmd_spec: SubprocCommand,
    cwd: &Path,
    envs: &[(&str, &OsStr)],
    timeout: Duration,
    stdout_cap: usize,
    stderr_cap: usize,
    control: Option<&SubprocControl>,
) -> Result<SubprocOutput, SubprocError> {
    let local_control;
    let control = match control {
        Some(c) => c,
        None => {
            local_control = SubprocControl::new();
            &local_control
        }
    };
    if control.is_cancelled() {
        return Err(SubprocError::Cancelled);
    }
    let started = Instant::now();
    let deadline = started + timeout;

    let mut cmd = match &cmd_spec {
        SubprocCommand::Shell(script) => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        }
        SubprocCommand::Argv { program, args } => {
            let mut c = Command::new(program);
            c.args(args);
            c
        }
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| SubprocError::Spawn(e.to_string()))?;
    let raw_pid = child.id();
    let pid = raw_pid as libc::pid_t;
    {
        let mut guard = control.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.cancelled {
            if pid > 0 {
                unsafe {
                    let _ = libc::killpg(pid, libc::SIGKILL);
                }
            }
            drop(guard);
            let _ = child.kill();
            let _ = child.wait();
            return Err(SubprocError::Cancelled);
        }
        guard.pgid = Some(pid);
    }

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    if let Some(out) = stdout.as_ref()
        && let Err(e) = set_fd_nonblocking(out.as_raw_fd())
    {
        cleanup_early_failure(control, pid, &mut child);
        return Err(SubprocError::Spawn(e.to_string()));
    }
    if let Some(err) = stderr.as_ref()
        && let Err(e) = set_fd_nonblocking(err.as_raw_fd())
    {
        cleanup_early_failure(control, pid, &mut child);
        return Err(SubprocError::Spawn(e.to_string()));
    }

    let mut out_bytes = Vec::new();
    let mut err_bytes = Vec::new();
    let mut out_trunc = false;
    let mut err_trunc = false;

    #[derive(Clone, Copy)]
    enum Outcome {
        Finished,
        Cancelled,
        TimedOut,
    }

    let mut leader_exited = false;
    let outcome = loop {
        if control.is_cancelled() {
            break Outcome::Cancelled;
        }
        drain_nonblocking(
            &mut stdout,
            stdout_cap,
            &mut out_bytes,
            &mut out_trunc,
            deadline,
            control,
        );
        drain_nonblocking(
            &mut stderr,
            stderr_cap,
            &mut err_bytes,
            &mut err_trunc,
            deadline,
            control,
        );
        if control.is_cancelled() {
            break Outcome::Cancelled;
        }
        if Instant::now() >= deadline {
            break Outcome::TimedOut;
        }
        if !leader_exited && child_exited_unreaped(raw_pid) {
            leader_exited = true;
            drain_nonblocking(
                &mut stdout,
                stdout_cap,
                &mut out_bytes,
                &mut out_trunc,
                deadline,
                control,
            );
            drain_nonblocking(
                &mut stderr,
                stderr_cap,
                &mut err_bytes,
                &mut err_trunc,
                deadline,
                control,
            );
        }
        if control.is_cancelled() {
            break Outcome::Cancelled;
        }
        if leader_exited && stdout.is_none() && stderr.is_none() {
            break Outcome::Finished;
        }
        let now = Instant::now();
        if now >= deadline {
            break Outcome::TimedOut;
        }
        let wait_for = deadline - now;
        let mut fds = [
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut nfds = 0usize;
        if let Some(out) = stdout.as_ref() {
            fds[nfds].fd = out.as_raw_fd();
            nfds += 1;
        }
        if let Some(err) = stderr.as_ref() {
            fds[nfds].fd = err.as_raw_fd();
            nfds += 1;
        }
        if nfds > 0 {
            let timeout_ms = (wait_for.as_millis() as libc::c_int).clamp(1, 20);
            let _ = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
        } else {
            let guard = control.state.lock().unwrap_or_else(|p| p.into_inner());
            if guard.cancelled {
                break Outcome::Cancelled;
            }
            let _ = control
                .wake
                .wait_timeout(guard, wait_for.min(Duration::from_millis(20)))
                .unwrap_or_else(|p| p.into_inner());
        }
    };

    let cancelled_under_lock = {
        let mut guard = control.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.pgid = None;
        if pid > 0 {
            unsafe {
                let _ = libc::killpg(pid, libc::SIGKILL);
            }
        }
        guard.cancelled
    };
    let outcome = if cancelled_under_lock {
        Outcome::Cancelled
    } else {
        outcome
    };
    if !matches!(outcome, Outcome::Finished) {
        let _ = child.kill();
    }
    let exit_status = child.wait();
    if !matches!(outcome, Outcome::Cancelled) {
        drain_remaining(&mut stdout, stdout_cap, &mut out_bytes, &mut out_trunc);
        drain_remaining(&mut stderr, stderr_cap, &mut err_bytes, &mut err_trunc);
    }
    drop(stdout);
    drop(stderr);

    match outcome {
        Outcome::Cancelled => Err(SubprocError::Cancelled),
        Outcome::TimedOut => Err(SubprocError::TimedOut {
            stdout: out_bytes,
            stderr: err_bytes,
        }),
        Outcome::Finished => match exit_status {
            Ok(status) => Ok(SubprocOutput {
                exit_code: status.code(),
                stdout: out_bytes,
                stderr: err_bytes,
                stdout_truncated: out_trunc,
                stderr_truncated: err_trunc,
                duration: started.elapsed(),
            }),
            Err(e) => Err(SubprocError::Spawn(e.to_string())),
        },
    }
}

fn cleanup_early_failure(
    control: &SubprocControl,
    pid: libc::pid_t,
    child: &mut std::process::Child,
) {
    let mut guard = control.state.lock().unwrap_or_else(|p| p.into_inner());
    guard.pgid = None;
    if pid > 0 {
        unsafe {
            let _ = libc::killpg(pid, libc::SIGKILL);
        }
    }
    drop(guard);
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn combined_snippet(stdout: &[u8], stderr: &[u8], max_chars: usize) -> Option<String> {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let mut combined = String::new();
    if !out.trim().is_empty() {
        combined.push_str(out.trim());
    }
    if !err.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(err.trim());
    }
    if combined.is_empty() {
        return None;
    }
    let count = combined.chars().count();
    if count <= max_chars {
        Some(combined)
    } else {
        let mut s: String = combined.chars().take(max_chars).collect();
        s.push('…');
        Some(s)
    }
}

/// Locate an executable by name along a `PATH`-formatted `OsStr`.
pub(crate) fn find_executable(path_var: &OsStr, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}
