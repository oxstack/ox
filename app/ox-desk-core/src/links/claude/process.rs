//! The reader delivers stock output in wire order. Only the writer owns stdin.
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const CLOSED_BY_DESKTOP: &str = "Connection closed by desktop";

pub(super) struct Process {
    pub(super) group: u32,
    write: mpsc::Sender<Value>,
    close: mpsc::Sender<String>,
    reaped: ReapStatus,
}

#[derive(Clone, Default)]
pub(crate) struct ReapStatus(Arc<AtomicBool>);

impl ReapStatus {
    pub(crate) fn confirmed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Process {
    pub(super) fn spawn(
        mut command: Command,
        mut frame: impl FnMut(&[u8]) -> io::Result<()> + Send + 'static,
        ready: Arc<AtomicBool>,
        closed: impl FnOnce(String, bool) + Send + 'static,
    ) -> io::Result<Self> {
        let mut child = command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let group = child.id();
        let (write, messages) = mpsc::channel::<Value>();
        let (close, ends) = mpsc::channel::<String>();
        let mut out = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut input = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stderr = child.stderr.take().expect("piped stderr");
        let eof = close.clone();
        let reaped = ReapStatus::default();
        let child_reaped = reaped.clone();
        thread::spawn(move || {
            let mut line = Vec::new();
            let result = (|| -> io::Result<()> {
                loop {
                    line.clear();
                    if line.capacity() > 256 * 1024 {
                        line.shrink_to(64 * 1024);
                    }
                    const LIMIT: u64 = 64 * 1024 * 1024;
                    let n = Read::by_ref(&mut out)
                        .take(LIMIT + 1)
                        .read_until(b'\n', &mut line)?;
                    if n == 0 {
                        return Ok(());
                    }
                    if n as u64 > LIMIT {
                        return Err(io::Error::other(
                            "Claude Code output exceeded the frame limit",
                        ));
                    }
                    frame(&line)?;
                }
            })();
            let _ = eof.send(
                result
                    .err()
                    .map_or_else(|| "Claude Code closed its output".into(), |e| e.to_string()),
            );
        });
        let broken = close.clone();
        thread::spawn(move || {
            for value in messages {
                let r = serde_json::to_writer(&mut input, &value)
                    .map_err(io::Error::from)
                    .and_then(|_| input.write_all(b"\n"))
                    .and_then(|_| input.flush());
                if let Err(e) = r {
                    let _ = broken.send(e.to_string());
                    break;
                }
            }
        });
        // Stock stderr can contain arbitrary provider/project diagnostics. Recognize the
        // helper's account failure without forwarding potentially sensitive lines to the GUI.
        let needs_login_flag = Arc::new(AtomicBool::new(false));
        let needs_login_reader = Arc::clone(&needs_login_flag);
        let (stderr_done_tx, stderr_done_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut stream = BufReader::new(stderr);
            let mut bytes = Vec::new();
            loop {
                bytes.clear();
                if Read::by_ref(&mut stream)
                    .take(8192)
                    .read_until(b'\n', &mut bytes)
                    .unwrap_or(0)
                    == 0
                {
                    break;
                }
                if String::from_utf8_lossy(&bytes)
                    .contains("no Claude subscription sign-in found. Run ox login claude first")
                {
                    needs_login_reader.store(true, Ordering::Release);
                }
            }
            let _ = stderr_done_tx.send(());
        });
        thread::spawn(move || {
            let init_deadline = std::time::Instant::now() + Duration::from_secs(30);
            let reason = loop {
                let wait = if ready.load(Ordering::Acquire) {
                    Duration::from_secs(2)
                } else {
                    let remaining =
                        init_deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        break "Claude Code timed out initializing the session".into();
                    }
                    remaining.min(Duration::from_secs(2))
                };
                match ends.recv_timeout(wait) {
                    Ok(reason) => break reason,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break "Connection closed".into();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if crate::links::child_exited_unreaped(child.id()) {
                            break "Claude Code exited".into();
                        }
                    }
                }
            };
            let was_ready = ready.swap(false, Ordering::AcqRel);
            let group = -(child.id() as i32);
            // Keep the direct child unreaped until the last signal: its group ID cannot be recycled.
            unsafe {
                libc::kill(group, libc::SIGTERM);
            }
            thread::sleep(Duration::from_millis(250));
            unsafe {
                libc::kill(group, libc::SIGKILL);
            }
            child_reaped
                .0
                .store(child.wait().is_ok(), Ordering::Release);
            // A command launched by Claude can retain stderr after its session exits.
            // Bound waiting for stderr EOF on all exit paths so Closed always fires.
            let needs_login = if was_ready && reason == CLOSED_BY_DESKTOP {
                false
            } else {
                let _ = stderr_done_rx.recv_timeout(Duration::from_millis(250));
                needs_login_flag.load(Ordering::Acquire)
            };
            closed(reason, needs_login);
        });
        Ok(Self {
            group,
            write,
            close,
            reaped,
        })
    }
    pub(super) fn reap_status(&self) -> ReapStatus {
        self.reaped.clone()
    }
    /// A handle the reader can use to answer a request without going through the link.
    pub(super) fn writer(&self) -> mpsc::Sender<Value> {
        self.write.clone()
    }
    pub(super) fn send(&self, value: Value) -> io::Result<()> {
        self.write
            .send(value)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Claude Code writer closed"))
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.close.send(CLOSED_BY_DESKTOP.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    };

    #[test]
    fn initialized_process_closes_with_stderr_inherited_by_a_detached_child() {
        const HELPER: &str = "OX_TEST_CLAUDE_DETACHED_STDERR_HELPER";
        const INITIALIZED: &str = "stock-client-ready";
        if let Some(socket) = std::env::var_os(HELPER) {
            let release = UnixStream::connect(socket).unwrap();
            let mut detached = Command::new("cat")
                .process_group(0)
                .stdin(Stdio::from(OwnedFd::from(release)))
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            println!("{INITIALIZED}");
            detached.wait().unwrap();
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("release");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "links::claude::process::tests::initialized_process_closes_with_stderr_inherited_by_a_detached_child",
            "--nocapture",
        ]);
        child.env(HELPER, socket);
        let ready = Arc::new(AtomicBool::new(false));
        let initialized = ready.clone();
        let (seen, observed) = mpsc::channel();
        let (report, closed) = mpsc::channel();
        let process = Process::spawn(
            child,
            move |frame| {
                if frame
                    .windows(INITIALIZED.len())
                    .any(|text| text == INITIALIZED.as_bytes())
                {
                    initialized.store(true, Ordering::Release);
                    let _ = seen.send(());
                }
                Ok(())
            },
            ready,
            move |reason, needs_login| {
                let _ = report.send((reason, needs_login));
            },
        )
        .unwrap();

        // Fixture startup is outside the close assertion. EOF drops the frame
        // sender if the helper exits before reporting readiness.
        observed
            .recv()
            .expect("fixture exited before initialization");
        let (release, _) = listener.accept().unwrap();
        drop(process);
        let (reason, needs_login) = closed
            .recv_timeout(Duration::from_secs(2))
            .expect("Closing an initialized runtime must not wait for a detached stderr writer");
        assert_eq!(reason, CLOSED_BY_DESKTOP);
        assert!(!needs_login);
        // The detached writer cannot exit until the test closes its stdin.
        drop(release);
    }

    #[test]
    fn unexpected_eof_closes_promptly_with_stderr_inherited_by_a_detached_child() {
        const HELPER: &str = "OX_TEST_CLAUDE_EOF_DETACHED_STDERR_HELPER";
        if let Some(socket) = std::env::var_os(HELPER) {
            let release = UnixStream::connect(socket).unwrap();
            eprintln!("no Claude subscription sign-in found. Run ox login claude first");
            // Intentionally exit without waiting so the detached grandchild keeps
            // stderr open after the direct child exits until the test drops `release`.
            #[allow(clippy::zombie_processes)]
            let _detached = Command::new("cat")
                .process_group(0)
                .stdin(Stdio::from(OwnedFd::from(release)))
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("release");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "links::claude::process::tests::unexpected_eof_closes_promptly_with_stderr_inherited_by_a_detached_child",
            "--nocapture",
        ]);
        child.env(HELPER, socket);
        let ready = Arc::new(AtomicBool::new(false));
        let (report, closed) = mpsc::channel();
        let _process = Process::spawn(
            child,
            |_| Ok(()),
            ready,
            move |reason, needs_login| {
                let _ = report.send((reason, needs_login));
            },
        )
        .unwrap();

        let (release, _) = listener.accept().unwrap();
        let (reason, needs_login) = closed
            .recv_timeout(Duration::from_secs(2))
            .expect("EOF exit must not hang waiting for a detached stderr writer");
        assert_eq!(reason, "Claude Code closed its output");
        assert!(needs_login);
        drop(release);
    }
}
