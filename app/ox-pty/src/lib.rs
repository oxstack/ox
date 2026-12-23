//! An operator-owned terminal process and bounded in-memory VT screen.

use correction::{Corrector, Step};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod correction;
mod ghostty;

pub use correction::{Agent, PtyInput, RefuseReason, ReplaceAnswer, ReplaceOutcome};
pub use ghostty::{
    ClipboardReadAuthorizer, ClipboardReadDecision, ClipboardWriter, EffectHandler, InputModes,
    KeyEvent, MouseAction, MouseButton, MouseEvent, MouseModifiers, MousePosition, Paste, Rgb,
    ScrollOutcome, TerminalHooks, TerminalTheme,
};
pub use ox_terminal_grid::{
    AuthorizedClipboardRead, Cell, CellWidth, ClipboardContent, ClipboardLocation, ClipboardRead,
    ClipboardWrite, CursorShape, Grid, PromptEvent, PromptKind, PromptMark, Row, TerminalEffect,
    Underline, ViewportState,
};

pub type Size = (u16, u16);
pub type Check = Box<dyn FnOnce() -> Result<(), String> + Send>;
pub type Outcome = Result<Option<i32>, String>;
pub type LineMatcher = Box<dyn Fn(&str) -> bool + Send>;
/// Receives a copy of every chunk of output the child writes, in order,
/// before the screen processes it. It runs on the PTY thread, so it must not
/// block.
pub type OutputTap = Box<dyn FnMut(&[u8]) + Send>;
/// Terminal configuration installed before the child can emit output.
#[derive(Default)]
pub struct TerminalOptions {
    pub theme: TerminalTheme,
    pub hooks: TerminalHooks,
    pub line_matcher: Option<LineMatcher>,
    pub interactive_shell: bool,
    pub output: Option<OutputTap>,
    /// The agent whose prompt takes corrections. `None` for every other program.
    pub agent: Option<Agent>,
}

pub struct Screen {
    engine: ghostty::Engine,
    started: bool,
    pub outcome: Option<Outcome>,
    /// Reported only to an operator viewing this PTY. Unknown modes are treated as private.
    pub echo: Option<bool>,
    line_capture: Option<LineCapture>,
    captured_line: Option<String>,
    output: Option<OutputTap>,
}

struct LineCapture {
    matches: LineMatcher,
    pending: Vec<u8>,
    overflow: bool,
}

impl LineCapture {
    fn process(&mut self, bytes: &[u8]) -> Option<String> {
        const MAX_LINE_BYTES: usize = 8192;
        for chunk in bytes.split_inclusive(|&b| b == b'\n') {
            let line = chunk.strip_suffix(b"\n");
            let data = line.unwrap_or(chunk);
            if self.pending.len() + data.len() > MAX_LINE_BYTES {
                self.overflow = true;
            }
            if !self.overflow {
                self.pending.extend(data);
            }
            if line.is_some() {
                if !self.overflow
                    && let Ok(line) = std::str::from_utf8(&self.pending)
                    && (self.matches)(line.trim())
                {
                    return Some(line.trim().to_owned());
                }
                self.pending.clear();
                self.overflow = false;
            }
        }
        None
    }
}

impl Screen {
    fn with_engine(engine: ghostty::Engine) -> Self {
        Self {
            engine,
            started: false,
            outcome: None,
            echo: None,
            line_capture: None,
            captured_line: None,
            output: None,
        }
    }

    pub fn started(&self) -> bool {
        self.started
    }

    /// Read the first complete matching line as the process wrote it, before terminal wrapping.
    pub fn take_captured_line(&mut self) -> Option<String> {
        self.captured_line.take()
    }

    pub fn grid(&mut self) -> io::Result<Grid> {
        self.engine.grid()
    }

    /// The viewport and its cursor, also when the program hides it. `None`
    /// while the program is redrawing or the cursor is outside the viewport.
    fn settled_view(&mut self) -> io::Result<Option<(Grid, (u16, u16))>> {
        if self.engine.synchronized_output() {
            return Ok(None);
        }
        let grid = self.engine.grid()?;
        Ok(self.engine.cursor_position()?.map(|cursor| (grid, cursor)))
    }

    /// The cursor in the viewport read last, also when the program hides it.
    pub fn cursor_position(&self) -> io::Result<Option<(u16, u16)>> {
        self.engine.cursor_position()
    }

    /// Take the dirty rows for the incremental viewport consumer.
    pub fn viewport_update(&mut self, full: bool) -> io::Result<ox_terminal_grid::ViewportUpdate> {
        self.engine.viewport_update(full)
    }

    pub fn size(&self) -> Size {
        self.engine.size()
    }

    pub fn input_modes(&self) -> InputModes {
        self.engine.input_modes()
    }

    pub fn encode_key(&self, key: KeyEvent<'_>) -> io::Result<Vec<u8>> {
        self.engine.encode_key(key)
    }

    pub fn encode_mouse(&mut self, event: MouseEvent) -> io::Result<Vec<u8>> {
        self.engine.encode_mouse(event)
    }

    pub fn encode_focus(&self, focused: bool) -> io::Result<Vec<u8>> {
        self.engine.encode_focus(focused)
    }

    /// Route a wheel event and return any bytes the caller should send to the PTY.
    /// Negative deltas scroll up. Use one unit per wheel detent or viewport row.
    pub fn route_scroll(
        &mut self,
        delta: isize,
        position: MousePosition,
        modifiers: MouseModifiers,
    ) -> io::Result<ScrollOutcome> {
        self.engine.route_scroll(delta, position, modifiers)
    }

    pub fn set_theme(&mut self, theme: &TerminalTheme) -> io::Result<()> {
        self.engine.set_theme(theme)
    }

    pub fn palette(&self) -> io::Result<[Rgb; 256]> {
        self.engine.palette()
    }

    pub fn hyperlink_at(&self, row: u16, column: u16) -> io::Result<Option<String>> {
        self.engine.hyperlink_at(row, column)
    }

    pub fn title(&self) -> io::Result<String> {
        self.engine.title()
    }

    /// The working directory as reported by the program, commonly an OSC 7 file URI.
    pub fn working_directory(&self) -> io::Result<String> {
        self.engine.working_directory()
    }

    pub fn set_terminal_hooks(&mut self, hooks: TerminalHooks) {
        self.engine.set_hooks(hooks);
    }

    pub fn scroll_viewport(&mut self, delta: isize) -> io::Result<()> {
        self.engine.scroll(Some(delta))
    }

    pub fn command_output(&self, row: u16, column: u16) -> io::Result<Option<String>> {
        self.engine.command_output(row, column)
    }

    pub fn jump_prompt(&mut self, backwards: bool) -> io::Result<()> {
        self.engine.jump_prompt(backwards)
    }

    pub fn find_history(&mut self, query: &str, backwards: bool) -> io::Result<bool> {
        self.engine.find_history(query, backwards)
    }

    /// Whether the viewport shows history above the live end.
    pub fn scrolled_back(&self) -> io::Result<bool> {
        self.engine.scrolled_back()
    }

    pub fn scroll_to_bottom(&mut self) -> io::Result<()> {
        self.engine.scroll(None)
    }

    fn process(&mut self, bytes: &[u8]) {
        if let Some(output) = &mut self.output {
            output(bytes);
        }
        self.engine.process(bytes);
        if let Some(capture) = &mut self.line_capture
            && let Some(line) = capture.process(bytes)
        {
            self.captured_line = Some(line);
            self.line_capture = None;
        }
    }

    fn queue_replies(&mut self, pending: &mut VecDeque<u8>) {
        const MAX_PENDING_INPUT: usize = 64 * 1024;
        let replies = self.engine.drain_replies();
        // A child can keep printing queries after it stops reading stdin.
        // Drop complete reply batches under pressure so output still drains.
        if replies.len() <= MAX_PENDING_INPUT.saturating_sub(pending.len()) {
            pending.extend(replies);
        }
    }
}

struct Display {
    size: Size,
    observe_echo: bool,
}

struct ForegroundProbe {
    leader: libc::pid_t,
    master: File,
}

struct TerminalActivity {
    interactive_shell: bool,
    started: Instant,
    last_io_ms: AtomicU64,
    exited: AtomicBool,
    foreground: Mutex<Option<ForegroundProbe>>,
}

impl TerminalActivity {
    fn new(interactive_shell: bool) -> Self {
        Self {
            interactive_shell,
            started: Instant::now(),
            last_io_ms: AtomicU64::new(0),
            exited: AtomicBool::new(false),
            foreground: Mutex::new(None),
        }
    }

    fn touch(&self) {
        let now = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_io_ms.store(now, Ordering::Relaxed);
    }

    fn is_busy(&self, idle_grace: Duration) -> bool {
        if self.exited.load(Ordering::Acquire) {
            return false;
        }
        if !self.interactive_shell {
            return true;
        }
        // Check recent I/O first (O(1) atomic) before locking `foreground`,
        // calling `tcgetpgrp`, or scanning process tables.
        let now = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last = self.last_io_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < idle_grace.as_millis().min(u64::MAX as u128) as u64 {
            return true;
        }
        let guard = self.foreground.lock().unwrap();
        let Some(probe) = guard.as_ref() else {
            return true;
        };
        let fg = unsafe { libc::tcgetpgrp(probe.master.as_raw_fd()) };
        let leader = probe.leader;
        if fg > 0 && fg != leader {
            return true;
        }
        drop(guard);
        has_session_children(leader)
    }
}

struct ClearForeground<'a>(&'a TerminalActivity);
impl Drop for ClearForeground<'_> {
    fn drop(&mut self) {
        *self.0.foreground.lock().unwrap() = None;
    }
}

#[derive(Clone)]
pub struct TerminalProbe(Arc<TerminalActivity>);

impl TerminalProbe {
    /// Whether this terminal is actively running work rather than an idle shell prompt.
    pub fn is_busy(&self, idle_grace: Duration) -> bool {
        self.0.is_busy(idle_grace)
    }
}

pub struct Terminal {
    input: flume::Sender<PtyInput>,
    /// The other end of `input` once the program is gone. A correction queued
    /// at that moment is still answered, by whoever empties the queue last.
    ended: Arc<OnceLock<flume::Receiver<PtyInput>>>,
    wake: UnixStream,
    display: Arc<Mutex<Display>>,
    activity: Arc<TerminalActivity>,
}

impl Terminal {
    pub fn start(
        project: PathBuf,
        command: TerminalCommand,
        check: Check,
        size: Size,
    ) -> io::Result<(Self, Arc<Mutex<Screen>>, flume::Receiver<()>)> {
        Self::start_with_line_capture(project, command, check, size, None)
    }

    pub fn start_shell(
        project: PathBuf,
        command: TerminalCommand,
        check: Check,
        size: Size,
    ) -> io::Result<(Self, Arc<Mutex<Screen>>, flume::Receiver<()>)> {
        Self::start_with_options(
            project,
            command,
            check,
            size,
            TerminalOptions {
                interactive_shell: true,
                ..TerminalOptions::default()
            },
        )
    }

    pub fn start_with_line_capture(
        project: PathBuf,
        command: TerminalCommand,
        check: Check,
        size: Size,
        matcher: Option<LineMatcher>,
    ) -> io::Result<(Self, Arc<Mutex<Screen>>, flume::Receiver<()>)> {
        Self::start_with_options(
            project,
            command,
            check,
            size,
            TerminalOptions {
                line_matcher: matcher,
                ..TerminalOptions::default()
            },
        )
    }

    pub fn start_with_options(
        project: PathBuf,
        command: TerminalCommand,
        check: Check,
        size: Size,
        options: TerminalOptions,
    ) -> io::Result<(Self, Arc<Mutex<Screen>>, flume::Receiver<()>)> {
        let (wake, mut listener) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        listener.set_nonblocking(true)?;
        let (input, events) = flume::bounded(64);
        let (changed, updates) = flume::bounded(1);
        let mut engine = ghostty::Engine::new(size)?;
        let TerminalOptions {
            theme,
            hooks,
            line_matcher,
            interactive_shell,
            output,
            agent,
        } = options;
        engine.set_theme(&theme)?;
        engine.set_hooks(hooks);
        let screen = Arc::new(Mutex::new(Screen {
            line_capture: line_matcher.map(|matches| LineCapture {
                matches,
                pending: Vec::new(),
                overflow: false,
            }),
            output,
            ..Screen::with_engine(engine)
        }));
        let activity = Arc::new(TerminalActivity::new(interactive_shell));
        let ended = Arc::new(OnceLock::new());
        let terminal = Self {
            input,
            ended: Arc::clone(&ended),
            wake,
            display: Arc::new(Mutex::new(Display {
                size,
                observe_echo: false,
            })),
            activity: Arc::clone(&activity),
        };
        let (worker_screen, desired) = (Arc::clone(&screen), Arc::clone(&terminal.display));
        std::thread::Builder::new()
            .name("ox-local-pty".into())
            .spawn(move || {
                let result = check().and_then(|_| {
                    // A review may have closed while the preflight was running.
                    if events.is_disconnected() {
                        return Ok(None);
                    }
                    let (master, mut child) = spawn(project, command, size, interactive_shell)
                        .map_err(|e| e.to_string())?;
                    worker_screen.lock().unwrap().started = true;
                    let _ = changed.try_send(());
                    // The waiter signals the poll loop on exit without reaping the leader. Its
                    // PID remains reserved until we have closed the entire PTY session.
                    let result = supervise(
                        master,
                        &mut child,
                        &mut listener,
                        &events,
                        &desired,
                        &worker_screen,
                        &changed,
                        &activity,
                        agent,
                    );
                    result.map_err(|e| e.to_string())
                });
                discard(ended.get_or_init(|| events));
                activity.exited.store(true, Ordering::Release);
                *activity.foreground.lock().unwrap() = None;
                worker_screen.lock().unwrap().outcome = Some(result);
                let _ = changed.try_send(());
            })?;
        Ok((terminal, screen, updates))
    }

    /// Whether this terminal is actively running work rather than an idle shell prompt.
    pub fn is_busy(&self, idle_grace: Duration) -> bool {
        self.activity.is_busy(idle_grace)
    }

    /// Lightweight probe that checks terminal activity without keeping PTY input open.
    pub fn activity_probe(&self) -> TerminalProbe {
        TerminalProbe(Arc::clone(&self.activity))
    }

    pub fn send(&self, data: Vec<u8>) -> bool {
        data.len() <= 32 * 1024 && self.queue_input(PtyInput::other(data))
    }

    /// Queue the encoded paste as one write batch so keystrokes cannot split it.
    pub fn send_paste(&self, data: Vec<u8>) -> bool {
        self.queue_input(PtyInput::other(data))
    }

    /// Queue input whose effect on an agent's prompt is known.
    pub fn queue_input(&self, input: PtyInput) -> bool {
        self.activity.touch();
        if self.ended.get().is_some() || self.input.try_send(input).is_err() {
            return false;
        }
        self.queued()
    }
    /// Wait for space in the PTY input queue without blocking the caller's executor.
    pub async fn send_input_async(&self, data: Vec<u8>) -> bool {
        self.queue_input_async(PtyInput::other(data)).await
    }

    /// Like [`Self::queue_input`], waiting for space in the queue.
    pub async fn queue_input_async(&self, input: PtyInput) -> bool {
        self.activity.touch();
        if self.ended.get().is_some() || self.input.send_async(input).await.is_err() {
            return false;
        }
        self.queued()
    }

    fn queued(&self) -> bool {
        if let Some(input) = self.ended.get() {
            discard(input);
            return false;
        }
        self.notify();
        true
    }

    pub fn resize(&self, size: Size) {
        let mut desired = self.display.lock().unwrap();
        if desired.size != size {
            desired.size = size;
            self.notify();
        }
    }
    pub fn observe_echo(&self) {
        self.display.lock().unwrap().observe_echo = true;
        self.notify();
    }
    fn notify(&self) {
        let _ = (&self.wake).write(&[1]);
    }
}

fn syscall(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn open_pair() -> io::Result<(File, File)> {
    // Open with close-on-exec from creation; other desktop threads can spawn children concurrently.
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    unsafe {
        let master = File::from_raw_fd(syscall(libc::posix_openpt(flags))?);
        let fd = master.as_raw_fd();
        syscall(libc::grantpt(fd))?;
        syscall(libc::unlockpt(fd))?;
        #[cfg(target_os = "linux")]
        let slave = syscall(libc::ioctl(fd, libc::TIOCGPTPEER, flags))?;
        #[cfg(target_os = "macos")]
        let slave = {
            let mut path = [0 as libc::c_char; 128];
            syscall(libc::ioctl(
                fd,
                libc::TIOCPTYGNAME.into(),
                path.as_mut_ptr(),
            ))?;
            syscall(libc::open(path.as_ptr(), flags))?
        };
        let slave = File::from_raw_fd(slave);
        // A program that reads whole lines leaves Backspace to the kernel,
        // which otherwise removes one byte of a letter such as `å`.
        let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
        syscall(libc::tcgetattr(slave.as_raw_fd(), mode.as_mut_ptr()))?;
        let mut mode = mode.assume_init();
        mode.c_iflag |= libc::IUTF8;
        syscall(libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &mode))?;
        Ok((master, slave))
    }
}

fn winsize(fd: RawFd, (rows, cols): Size) -> io::Result<()> {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        syscall(libc::ioctl(fd, libc::TIOCSWINSZ, &size))?;
    }
    Ok(())
}

fn spawn(
    project: PathBuf,
    command: TerminalCommand,
    size: Size,
    interactive_shell: bool,
) -> io::Result<(File, Child)> {
    let (master, slave) = open_pair()?;
    let fd = master.as_raw_fd();
    winsize(fd, size)?;
    unsafe {
        syscall(libc::fcntl(
            fd,
            libc::F_SETFL,
            syscall(libc::fcntl(fd, libc::F_GETFL))? | libc::O_NONBLOCK,
        ))?;
    }
    let mut process = Command::new(&command.program);
    environment::configure(&mut process);
    // A native session resumes from the same stock configuration and history directories.
    for key in ["CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
        if let Some(directory) = std::env::var_os(key) {
            process.env(key, directory);
        }
    }
    if !interactive_shell {
        process
            .env("HISTFILE", "/dev/null")
            .env("LESSHISTFILE", "-");
    }
    process
        .args(command.args)
        .current_dir(project)
        .env("TERM", "xterm-256color")
        .env("PATH", child_path())
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // Only async-signal-safe syscalls between fork and exec. stdin already refers to the slave.
    unsafe {
        process.pre_exec(|| {
            syscall(libc::setsid())?;
            syscall(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
            Ok(())
        });
    }
    Ok((master, process.spawn()?))
}

fn wait_for_exit(leader: libc::pid_t) -> io::Result<()> {
    loop {
        let mut info = std::mem::MaybeUninit::zeroed();
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                leader as _,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if result >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn supervise(
    mut master: File,
    child: &mut Child,
    wake: &mut UnixStream,
    input: &flume::Receiver<PtyInput>,
    desired: &Mutex<Display>,
    screen: &Mutex<Screen>,
    changed: &flume::Sender<()>,
    activity: &TerminalActivity,
    agent: Option<Agent>,
) -> io::Result<Option<i32>> {
    let leader = child.id() as libc::pid_t;
    if let Ok(probe_master) = master.try_clone() {
        *activity.foreground.lock().unwrap() = Some(ForegroundProbe {
            leader,
            master: probe_master,
        });
    }
    let clear_foreground = ClearForeground(activity);
    let result = std::thread::scope(|scope| -> io::Result<bool> {
        let mut waiter = None;
        let result = UnixStream::pair().and_then(|(exit, watched)| {
            waiter = Some(
                std::thread::Builder::new()
                    .name("ox-local-pty-wait".into())
                    .spawn_scoped(scope, move || {
                        // Closing this socket wakes poll even when a background job retains the slave.
                        let _notify = exit;
                        wait_for_exit(leader)
                    })?,
            );
            pump(
                &mut master,
                wake,
                watched.as_raw_fd(),
                input,
                desired,
                screen,
                changed,
                activity,
                agent,
            )
        });
        drop(clear_foreground);
        terminate(leader, master.as_raw_fd());
        // On macOS the exiting shell can wait for unread terminal output
        // to drain. The pump has already stopped, so close both master
        // handles before waiting for exit, including on setup failure.
        drop(master);
        if let Some(waiter) = waiter {
            waiter
                .join()
                .map_err(|_| io::Error::other("Terminal wait failed"))??;
        }
        result
    });
    let status = child.wait()?;
    Ok(if result? { status.code() } else { None })
}

#[cfg(target_os = "linux")]
fn session_candidates() -> Vec<libc::pid_t> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect()
}
#[cfg(target_os = "macos")]
fn session_candidates() -> Vec<libc::pid_t> {
    // libproc returns a count of PIDs, not a byte length. Only live members of this
    // specific session will receive a signal.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0; count as usize + 128];
    let n = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<libc::pid_t>()) as _,
        )
    };
    pids.truncate(n.max(0) as usize);
    pids
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .map(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn is_zombie(pid: libc::pid_t) -> bool {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    n == size && info.pbi_status == libc::SZOMB
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn is_zombie(_pid: libc::pid_t) -> bool {
    false
}

/// Whether any live process other than the shell leader belongs to this PTY session,
/// including quiet background jobs (`sleep 60 &`) whose foreground group returned to the shell.
fn has_session_children(leader: libc::pid_t) -> bool {
    session_candidates().into_iter().any(|pid| {
        pid > 0 && pid != leader && unsafe { libc::getsid(pid) } == leader && !is_zombie(pid)
    })
}

fn terminate(leader: libc::pid_t, master: RawFd) {
    // Keep the session leader unreaped until its process groups have been signalled.

    unsafe {
        let foreground = libc::tcgetpgrp(master);
        if foreground > 0 && foreground != leader {
            libc::kill(-foreground, libc::SIGHUP);
            libc::kill(-foreground, libc::SIGKILL);
        }
        libc::kill(-leader, libc::SIGHUP);
        libc::kill(-leader, libc::SIGKILL);
    }
    // A job-control shell puts background pipelines in additional process groups.
    for pid in session_candidates() {
        if pid != leader && pid > 0 && unsafe { libc::getsid(pid) } == leader {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

const READ_BATCH_LIMIT: usize = 256 * 1024;
const ECHO_POLL_INTERVAL: Duration = Duration::from_millis(50);
const EXIT_TAIL_BYTES: usize = 1024 * 1024;
const EXIT_TAIL_DEADLINE: Duration = Duration::from_millis(25);

/// Drop queued input. Corrections in it answer that the terminal ended.
fn discard(input: &flume::Receiver<PtyInput>) {
    while input.try_recv().is_ok() {}
}

/// Reusable storage for one batch of program output.
struct Output {
    buffer: [u8; 16384],
    overflow: [u8; 16384],
    batch: Vec<u8>,
    total: usize,
}

struct ReadEnd {
    closed: bool,
    error: Option<io::Error>,
}

impl Output {
    fn new() -> Self {
        Self {
            buffer: [0; 16384],
            overflow: [0; 16384],
            batch: Vec::new(),
            total: 0,
        }
    }

    fn data(&self) -> &[u8] {
        if self.batch.is_empty() {
            &self.buffer[..self.total]
        } else {
            &self.batch
        }
    }

    /// Read what the program has written, up to one batch.
    fn read(&mut self, master: &mut File) -> ReadEnd {
        self.batch.clear();
        self.total = 0;
        let mut end = ReadEnd {
            closed: false,
            error: None,
        };
        loop {
            let result = if self.batch.is_empty() && self.total < self.buffer.len() {
                master.read(&mut self.buffer[self.total..])
            } else {
                master.read(&mut self.overflow)
            };
            match result {
                Ok(0) => {
                    end.closed = true;
                    break;
                }
                Ok(n) => {
                    if self.batch.is_empty() && self.total < self.buffer.len() {
                        self.total += n;
                    } else {
                        if self.batch.is_empty() {
                            self.batch
                                .reserve((self.total + n).clamp(64 * 1024, READ_BATCH_LIMIT));
                            self.batch.extend_from_slice(&self.buffer[..self.total]);
                        }
                        self.batch.extend_from_slice(&self.overflow[..n]);
                        self.total += n;
                    }
                    if self.total >= READ_BATCH_LIMIT {
                        break;
                    }
                }
                Err(e) if e.raw_os_error() == Some(libc::EIO) => {
                    end.closed = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    end.error = Some(e);
                    break;
                }
            }
        }
        end
    }

    fn release_unused(&mut self) {
        if self.batch.is_empty() && self.batch.capacity() > 0 {
            self.batch = Vec::new();
        }
    }
}

/// Write queued input until the program stops taking it.
fn write_input(master: &mut impl Write, pending: &mut VecDeque<u8>) -> io::Result<bool> {
    match master.write(pending.as_slices().0) {
        Ok(n) => {
            pending.drain(..n);
            Ok(true)
        }
        Err(e)
            if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted =>
        {
            Ok(false)
        }
        // The child can exit before reading a queued reply. Still drain
        // its output and report the real wait status.
        Err(e) if e.raw_os_error() == Some(libc::EIO) => {
            pending.clear();
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Take the next step of the queued input. `None` when there is nothing to do
/// yet, or whether something was written.
fn advance_input(
    master: &mut impl Write,
    pending: &mut VecDeque<u8>,
    corrector: &mut Corrector,
    screen: &Mutex<Screen>,
    up_to_date: bool,
    line_mode: impl FnOnce() -> bool,
) -> io::Result<Option<bool>> {
    Ok(Some(
        match corrector.advance(Instant::now(), screen, up_to_date, line_mode) {
            Step::Write(bytes) => {
                pending.extend(bytes);
                false
            }
            // Leave no time for the screen to change after the check. What the
            // terminal does not take now goes out before any other input.
            Step::Correct(bytes) => {
                pending.extend(bytes);
                write_input(master, pending)?
            }
            Step::Again => false,
            Step::Rest => return Ok(None),
        },
    ))
}

/// The terminal's local modes. The master reports the ones the program set.
fn local_modes(fd: RawFd) -> Option<libc::tcflag_t> {
    let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
    (unsafe { libc::tcgetattr(fd, mode.as_mut_ptr()) } == 0)
        .then(|| unsafe { mode.assume_init() }.c_lflag)
}

#[allow(clippy::too_many_arguments)]
fn pump(
    master: &mut File,
    wake: &mut UnixStream,
    exited: RawFd,
    input: &flume::Receiver<PtyInput>,
    desired: &Mutex<Display>,
    screen: &Mutex<Screen>,
    changed: &flume::Sender<()>,
    activity: &TerminalActivity,
    agent: Option<Agent>,
) -> io::Result<bool> {
    let mut pending = VecDeque::<u8>::new();
    let mut corrector = Corrector::new(agent);
    let mut output = Output::new();
    let (mut size, mut last_echo) = {
        let view = screen.lock().unwrap();
        (view.size(), view.echo)
    };
    let mut last_echo_check: Option<Instant> = None;
    let mut slave_open = true;
    loop {
        if input.is_disconnected() {
            return Ok(false);
        }
        if !slave_open {
            // Once the slave side is closed, `POLLOUT` will never fire again;
            // drop queued input so bounded `send_input_async` callers never stall.
            pending.clear();
            corrector.clear();
            discard(input);
        } else {
            corrector.take_input(input);
        }
        while slave_open && pending.is_empty() {
            if input.is_disconnected() {
                return Ok(false);
            }
            let mut up_to_date = true;
            if corrector.reads_screen() {
                let end = output.read(master);
                if output.total > 0 {
                    activity.touch();
                    let mut view = screen.lock().unwrap();
                    view.process(output.data());
                    view.queue_replies(&mut pending);
                    drop(view);
                    let _ = changed.try_send(());
                }
                output.release_unused();
                if let Some(e) = end.error {
                    return Err(e);
                }
                if end.closed {
                    slave_open = false;
                    pending.clear();
                    corrector.clear();
                    break;
                }
                // An answer to the program goes before new input.
                if !pending.is_empty() {
                    break;
                }
                // A full batch means that more output is waiting.
                up_to_date = output.total < READ_BATCH_LIMIT;
            }
            let fd = master.as_raw_fd();
            let line_mode = || local_modes(fd).is_none_or(|modes| modes & libc::ICANON != 0);
            match advance_input(
                master,
                &mut pending,
                &mut corrector,
                screen,
                up_to_date,
                line_mode,
            )? {
                Some(true) => activity.touch(),
                Some(false) => {}
                None => break,
            }
            corrector.take_input(input);
        }
        let (new_size, observe_echo) = {
            let display = desired.lock().unwrap();
            (display.size, display.observe_echo && slave_open)
        };
        if slave_open && new_size != size {
            winsize(master.as_raw_fd(), new_size)?;
            let mut view = screen.lock().unwrap();
            view.engine.resize(new_size)?;
            view.queue_replies(&mut pending);
            size = new_size;
            let _ = changed.try_send(());
        }
        let mut fds = [
            libc::pollfd {
                fd: if slave_open { master.as_raw_fd() } else { -1 },
                events: libc::POLLIN | if pending.is_empty() { 0 } else { libc::POLLOUT },
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: exited,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // A password reader can switch termios after writing its prompt, or without any
        // output at all. Only a live phone terminal needs this bounded idle mode check.
        let mut timeout = if observe_echo { 200 } else { -1 };
        if let Some(deadline) = corrector.deadline().filter(|_| pending.is_empty()) {
            // Round up, so the deadline has passed when the wait ends.
            let left = deadline.saturating_duration_since(Instant::now());
            let left = left.as_micros().div_ceil(1000) as libc::c_int;
            timeout = if timeout < 0 { left } else { timeout.min(left) };
        }
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, timeout) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if ready == 0 {
            output.batch = Vec::new();
        }
        if observe_echo {
            let should_check = ready == 0
                || fds[0].revents & libc::POLLIN == 0
                || last_echo_check.is_none_or(|at| at.elapsed() >= ECHO_POLL_INTERVAL);
            if should_check {
                last_echo_check = Some(Instant::now());
                let echo = local_modes(master.as_raw_fd()).map(|modes| modes & libc::ECHO != 0);
                if echo != last_echo {
                    last_echo = echo;
                    let mut view = screen.lock().unwrap();
                    view.echo = echo;
                    let _ = changed.try_send(());
                }
            }
        }
        if fds[1].revents != 0 {
            let _ = wake.read(&mut output.buffer);
            if input.is_disconnected() {
                return Ok(false);
            }
        }
        if fds[0].revents & libc::POLLOUT != 0
            && !pending.is_empty()
            && write_input(master, &mut pending)?
        {
            activity.touch();
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let end = output.read(master);
            slave_open = !end.closed;
            if !slave_open {
                pending.clear();
                corrector.clear();
                discard(input);
            }
            if output.total > 0 {
                activity.touch();
                {
                    let mut view = screen.lock().unwrap();
                    view.process(output.data());
                    view.queue_replies(&mut pending);
                }
                if !slave_open {
                    pending.clear();
                }
                let _ = changed.try_send(());
                output.release_unused();
                if let Some(e) = end.error {
                    return Err(e);
                }
                if slave_open && fds[2].revents == 0 {
                    continue;
                }
            } else if let Some(e) = end.error {
                return Err(e);
            }
        }
        if fds[2].revents != 0 {
            // The exit signal can arrive independently of master readability.
            // Cap both bytes and wall-clock time so a surviving writer cannot hold
            // the session open while preserving burst output from fast-exiting commands.
            if slave_open {
                let deadline = Instant::now() + EXIT_TAIL_DEADLINE;
                let mut drained = 0usize;
                while drained < EXIT_TAIL_BYTES && Instant::now() < deadline {
                    output.batch.clear();
                    let mut chunk = 0usize;
                    let mut done = false;
                    while drained + chunk < EXIT_TAIL_BYTES
                        && chunk < READ_BATCH_LIMIT
                        && Instant::now() < deadline
                    {
                        match master.read(&mut output.buffer) {
                            Ok(n) if n > 0 => {
                                output.batch.extend_from_slice(&output.buffer[..n]);
                                chunk += n;
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            _ => {
                                done = true;
                                break;
                            }
                        }
                    }
                    if chunk > 0 {
                        screen.lock().unwrap().process(&output.batch);
                        drained += chunk;
                    }
                    if done {
                        break;
                    }
                }
            }
            return Ok(true);
        }
    }
}

use std::{
    env,
    ffi::{OsStr, OsString},
};
// Login services can start without SHELL in their environment.
fn account_shell() -> Option<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};
    let mut user = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut entry = std::ptr::null_mut();
    let size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buffer = vec![
        0;
        usize::try_from(size)
            .ok()
            .filter(|size| *size > 0)
            .unwrap_or(16_384)
    ];
    unsafe {
        if libc::getpwuid_r(
            libc::getuid(),
            user.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut entry,
        ) != 0
            || entry.is_null()
            || (*entry).pw_shell.is_null()
        {
            return None;
        }
        let path = PathBuf::from(OsStr::from_bytes(
            CStr::from_ptr((*entry).pw_shell).to_bytes(),
        ));
        path.is_absolute().then_some(path)
    }
}

#[derive(Clone)]
pub struct TerminalCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl TerminalCommand {
    pub fn shell() -> Self {
        let program = std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(account_shell)
            .unwrap_or_else(|| PathBuf::from("/bin/sh"));
        Self {
            program,
            args: vec!["-i".into()],
        }
    }

    pub fn resolve(&mut self) -> Result<(), String> {
        if self.program.is_absolute() {
            return Ok(());
        }
        if self.program.components().count() != 1
            || self.program.file_name() != Some(self.program.as_os_str())
        {
            return Err("Use an absolute program path or a program on PATH.".into());
        }
        use std::os::unix::fs::PermissionsExt;
        self.program = std::env::split_paths(&child_path())
            .map(|dir| dir.join(&self.program))
            .find(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .ok_or_else(|| format!("Cannot find {} on PATH.", self.program.display()))?;
        Ok(())
    }
    pub fn preview(&self) -> Result<String, String> {
        if !self.program.is_absolute() {
            return Err("The program path must be absolute.".into());
        }
        std::iter::once(self.program.as_os_str())
            .chain(self.args.iter().map(OsString::as_os_str))
            .map(quote)
            .collect::<Result<Vec<_>, _>>()
            .map(|parts| parts.join(" "))
    }
}

fn quote(value: &OsStr) -> Result<String, String> {
    let s = value
        .to_str()
        .ok_or("The command contains a non-UTF-8 argument.")?;
    if s.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }) {
        return Err("The command contains a hidden control character.".into());
    }
    if !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_./-+:,@%=".contains(&c))
    {
        Ok(s.to_owned())
    } else {
        Ok(format!("'{}'", s.replace('\'', "'\"'\"'")))
    }
}

/// Finder and desktop-entry launches often inherit a shorter PATH than terminals.
pub fn child_path() -> OsString {
    let mut paths: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| {
            env::split_paths(&path)
                .filter(|p| p.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        paths.extend(
            [
                ".local/bin",
                ".cargo/bin",
                ".local/share/mise/shims",
                ".local/share/mise/command-wrappers/bin",
                ".npm-global/bin",
                ".volta/bin",
            ]
            .map(|p| home.join(p)),
        );
    }
    paths.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    env::join_paths(paths).unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into())
}

#[cfg(test)]
mod tests;

mod environment;
