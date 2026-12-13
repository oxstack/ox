//! One owned stdio process group. Only its writer thread touches stdin.
use crate::codex::{
    frame::{Frame, ReplyTarget, RequestId},
    request::{Call, Outgoing},
};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

// A fast path for ordinary RPCs, not a limit on a local conversation.
const STDOUT_BUFFER: usize = 256 * 1024;
const STDERR_LINE_LIMIT: u64 = 8192;
const STDERR_LINES: usize = 12;
const STDERR_LINE_CHARS: usize = 512;
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

pub struct Launch {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub directory: PathBuf,
    pub path: OsString,
}

pub use super::LinkEvent;

pub struct Link {
    _credential: Option<crate::helper_identity::Credential>,
    group: u32,
    methods: Arc<Mutex<HashMap<i64, crate::codex::frame::ReplyTarget>>>,
    writes: mpsc::Sender<Outgoing>,
    close: mpsc::Sender<String>,
}

impl Link {
    pub const DISPLAY_NAME: &'static str = "Codex";
    pub fn spawn(
        launch: Launch,
        receive: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let mut command = Command::new(launch.executable);
        command
            .args(launch.arguments)
            .current_dir(launch.directory)
            .env("PATH", launch.path);
        Self::from_command(command, receive)
    }

    pub fn from_command(
        mut command: Command,
        receive: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let credential = crate::helper_identity::Credential::issue(&mut command)?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let group = child.id();
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (writes, messages) = mpsc::channel::<Outgoing>();
        let (close, closing) = mpsc::channel::<String>();
        let receive = Arc::new(receive);
        let output_event = receive.clone();
        let read_close = close.clone();
        let methods = Arc::new(Mutex::new(HashMap::new()));
        let reading = methods.clone();
        thread::spawn(move || {
            let result = (|| -> io::Result<()> {
                let mut output = BufReader::new(stdout);
                let mut bytes = Vec::new();
                while let Some(frame) = read_stdout_frame(&mut output, &mut bytes, |id| match id {
                    RequestId::Number(n) => reading.lock().unwrap().remove(n),
                    RequestId::Text(_) => None,
                })? {
                    output_event(LinkEvent::Frame(frame));
                }
                Ok(())
            })();
            let _ = read_close.send(
                result
                    .err()
                    .map(|err| err.to_string())
                    .unwrap_or_else(|| "Codex closed its output".into()),
            );
        });
        let write_close = close.clone();
        thread::spawn(move || {
            let mut input = BufWriter::new(stdin);
            for message in messages {
                let result = serde_json::to_writer(&mut input, &message.encode())
                    .map_err(io::Error::from)
                    .and_then(|_| input.write_all(b"\n"))
                    .and_then(|_| input.flush());
                if let Err(err) = result {
                    let _ = write_close.send(err.to_string());
                    break;
                }
            }
        });
        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(STDERR_LINES)));
        let stderr_capture = Arc::clone(&stderr_tail);
        let (stderr_done_tx, stderr_done_rx) = mpsc::channel();
        thread::spawn(move || {
            // Enough for a whole `ox` launch error (first line, why and fix).
            let mut stream = BufReader::new(stderr);
            let mut bytes = Vec::new();
            while read_bounded_stderr_line(&mut stream, &mut bytes) {
                let line = String::from_utf8_lossy(&bytes);
                let trimmed = line.trim_end_matches(['\r', '\n']);
                let bounded: String = trimmed.chars().take(STDERR_LINE_CHARS).collect();
                let mut tail = stderr_capture.lock().unwrap_or_else(|e| e.into_inner());
                if tail.len() == STDERR_LINES {
                    tail.pop_front();
                }
                tail.push_back(bounded);
            }
            let _ = stderr_done_tx.send(());
        });
        thread::spawn(move || {
            let reason = loop {
                match closing.recv_timeout(Duration::from_secs(2)) {
                    Ok(reason) => break reason,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break "Connection closed".into();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if super::child_exited_unreaped(child.id()) {
                            break "Codex exited".into();
                        }
                    }
                }
            };
            let group = -(child.id() as i32);
            // The direct child stays unreaped until the group signals are sent. Its PID
            // cannot be recycled as a new process group during the grace period.
            unsafe { libc::kill(group, libc::SIGTERM) };
            thread::sleep(Duration::from_millis(250));
            unsafe { libc::kill(group, libc::SIGKILL) };
            let _ = child.wait();
            let _ = stderr_done_rx.recv_timeout(STDERR_DRAIN_TIMEOUT);
            let stderr_tail = stderr_tail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            receive(LinkEvent::Closed {
                reason,
                stderr_tail,
            });
        });
        Ok(Self {
            _credential: credential,
            group,
            writes,
            close,
            methods,
        })
    }

    pub(crate) fn process_group(&self) -> u32 {
        self.group
    }

    pub fn request(&self, seq: i64, call: Call) -> io::Result<()> {
        let target = match &call {
            Call::GuardianHistory { before, .. } => ReplyTarget::GuardianPage {
                before: before.clone(),
            },
            _ => ReplyTarget::Method(call.method()),
        };
        self.methods.lock().unwrap().insert(seq, target);
        let result = self.send(Outgoing::Request(seq, call));
        if result.is_err() {
            self.forget(seq);
        }
        result
    }
    pub(crate) fn forget(&self, seq: i64) {
        self.methods.lock().unwrap().remove(&seq);
    }
    pub fn initialized(&self) -> io::Result<()> {
        self.send(Outgoing::Initialized)
    }
    pub fn answer(&self, id: RequestId, answer: crate::codex::ask::Answer) -> io::Result<()> {
        self.send(Outgoing::Answer(id, answer))
    }
    pub fn reject(&self, id: RequestId, code: i64, message: &str) -> io::Result<()> {
        self.send(Outgoing::Reject(id, code, message.into()))
    }
    fn send(&self, message: Outgoing) -> io::Result<()> {
        self.writes
            .send(message)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Codex writer closed"))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.close.send("Connection closed by desktop".into());
    }
}

/// The child writes one JSON object per line. Keep the fast slice decoder for
/// small frames. For a large history page, feed the prefix and the rest of
/// that line to the same decoder without buffering a second copy of the page.
fn read_stdout_frame(
    input: &mut impl BufRead,
    prefix: &mut Vec<u8>,
    lookup: impl FnOnce(&RequestId) -> Option<ReplyTarget>,
) -> io::Result<Option<Frame>> {
    prefix.clear();
    let n = Read::by_ref(input)
        .take(STDOUT_BUFFER as u64)
        .read_until(b'\n', prefix)?;
    if n == 0 {
        return Ok(None);
    }
    if n < STDOUT_BUFFER || prefix.last() == Some(&b'\n') {
        return Frame::decode_local_reply(prefix, lookup).map(Some);
    }
    let line = prefix.as_slice().chain(LineTail { input, done: false });
    Frame::decode_local_stream(BufReader::new(line), lookup).map(Some)
}

/// Report EOF at the newline, even if another reply is already in the pipe.
/// Waiting for the pipe to close would deadlock a long-lived app-server.
struct LineTail<'a, R> {
    input: &'a mut R,
    done: bool,
}

impl<R: BufRead> Read for LineTail<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        let available = self.input.fill_buf()?;
        let chunk = &available[..available.len().min(out.len())];
        let n = match chunk.iter().position(|&byte| byte == b'\n') {
            Some(index) => {
                self.done = true;
                index + 1
            }
            None => chunk.len(),
        };
        out[..n].copy_from_slice(&chunk[..n]);
        self.input.consume(n);
        Ok(n)
    }
}

/// Read up to `STDERR_LINE_LIMIT` bytes of one stderr line, discarding any
/// trailing bytes of an overlong line so a single huge line cannot grow memory
/// or flood the bounded diagnostic tail.
fn read_bounded_stderr_line(stream: &mut impl BufRead, bytes: &mut Vec<u8>) -> bool {
    bytes.clear();
    let n = Read::by_ref(stream)
        .take(STDERR_LINE_LIMIT)
        .read_until(b'\n', bytes)
        .unwrap_or(0);
    if n == 0 {
        return false;
    }
    if n as u64 == STDERR_LINE_LIMIT && bytes.last() != Some(&b'\n') {
        let mut discard = Vec::new();
        loop {
            discard.clear();
            let skipped = Read::by_ref(stream)
                .take(STDERR_LINE_LIMIT)
                .read_until(b'\n', &mut discard)
                .unwrap_or(0);
            if skipped == 0 || discard.last() == Some(&b'\n') {
                break;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn resume_with_large_generated_images_keeps_the_thread_and_the_next_rpc() {
        use crate::codex::{names::Method, reply::Reply};
        use crate::transcript::item::Item;

        // Produce more than the old 64 MiB limit without a giant test input allocation.
        let start = br#"{"id":7,"result":{"model":"gpt-5","modelProvider":"openai","thread":{"id":"trip","cwd":"/work","modelProvider":"openai"},"initialTurnsPage":{"data":[{"id":"t","status":"completed","items":[{"id":"first","type":"agentMessage","text":"Before"}"#;
        let mut wire: Box<dyn Read> = Box::new(start.as_slice());
        for i in 0..8 {
            let image = format!(
                r#",{{"id":"img-{i}","type":"imageGeneration","status":"completed","result":""#
            );
            wire = Box::new(
                wire.chain(io::Cursor::new(image))
                    .chain(io::repeat(b'A').take(8 * 1024 * 1024))
                    .chain(&b"\"}"[..]),
            );
        }
        let end = br#",{"id":"last","type":"agentMessage","text":"After"}]}]}}}
{"id":8,"result":null}
"#;
        let mut input = BufReader::new(wire.chain(end.as_slice()));
        let mut prefix = Vec::new();
        let frame = read_stdout_frame(&mut input, &mut prefix, |id| {
            assert_eq!(*id, RequestId::Number(7));
            Some(ReplyTarget::Method(Method::Resume))
        })
        .unwrap()
        .unwrap();
        let Frame::Reply {
            result: Ok(Reply::Resume(resume, None)),
            ..
        } = frame
        else {
            panic!("missing resume");
        };
        assert_eq!(resume.thread.id, "trip");
        let page = resume.initial_turns_page.unwrap();
        let items = &page.data[0].items;
        assert_eq!(items.len(), 10);
        assert!(matches!(&items[0].item, Item::AgentMessage { text, .. } if text == "Before"));
        assert!(
            matches!(&items[1].item, Item::Unknown { kind, status } if kind == "imageGeneration" && status == "completed")
        );
        assert!(matches!(&items[9].item, Item::AgentMessage { text, .. } if text == "After"));
        assert_eq!(prefix.len(), STDOUT_BUFFER);
        assert!(matches!(
            read_stdout_frame(&mut input, &mut prefix, |_| None).unwrap(),
            Some(Frame::Reply {
                id: RequestId::Number(8),
                result: Ok(Reply::Unknown(_))
            })
        ));
        assert!(
            read_stdout_frame(&mut input, &mut prefix, |_| None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn streamed_reply_can_split_utf8_and_cannot_consume_a_following_record() {
        use crate::codex::reply::Reply;
        let mut input = br#"{"id":3,"result":""#.to_vec();
        input.resize(STDOUT_BUFFER - 1, b'a');
        input.extend_from_slice("ø\\nend\"}\r\n".as_bytes());
        input.extend_from_slice(br#"{"id":4,"result":"ok"}"#);
        let mut reader = BufReader::with_capacity(47, input.as_slice());
        let mut prefix = Vec::new();
        for (seq, suffix) in [(3, "ø\nend"), (4, "ok")] {
            let frame = read_stdout_frame(&mut reader, &mut prefix, |_| None)
                .unwrap()
                .unwrap();
            assert!(
                matches!(frame, Frame::Reply { id: RequestId::Number(n), result: Ok(Reply::Unknown(value)) }
                if n == seq && value.as_str().unwrap().ends_with(suffix))
            );
        }
    }

    #[test]
    fn an_incomplete_large_record_cannot_borrow_the_next_line() {
        let mut input = vec![b' '; STDOUT_BUFFER];
        input.extend_from_slice(b"{\"id\":3,\"result\":\n{\"id\":4,\"result\":null}\n");
        let mut stream = input.as_slice();
        let mut prefix = Vec::new();
        assert!(
            read_stdout_frame(&mut stream, &mut prefix, |_| panic!("incomplete reply")).is_err()
        );
        assert!(matches!(
            read_stdout_frame(&mut stream, &mut prefix, |_| None).unwrap(),
            Some(Frame::Reply {
                id: RequestId::Number(4),
                ..
            })
        ));
    }

    #[test]
    fn bounded_stderr_line_discards_overflow_without_splitting_into_extra_lines() {
        let huge = format!("{}\nsecond\n", "x".repeat(STDERR_LINE_LIMIT as usize + 128));
        let mut reader = BufReader::new(huge.as_bytes());
        let mut buf = Vec::new();

        assert!(read_bounded_stderr_line(&mut reader, &mut buf));
        assert_eq!(buf.len(), STDERR_LINE_LIMIT as usize);

        assert!(read_bounded_stderr_line(&mut reader, &mut buf));
        assert_eq!(buf, b"second\n");

        assert!(!read_bounded_stderr_line(&mut reader, &mut buf));
    }

    #[test]
    fn link_closes_promptly_when_detached_child_inherits_stderr() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("release");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut child = Command::new("python3");
        child.args([
            "-c",
            r#"
import socket, subprocess, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
print("codex helper diagnostic", file=sys.stderr, flush=True)
subprocess.Popen(
    ["cat"],
    stdin=s.fileno(),
    stdout=subprocess.DEVNULL,
    start_new_session=True,
    close_fds=False,
)
"#,
        ]);
        child.arg(&socket);

        let (tx, rx) = mpsc::channel();
        let _link = Link::from_command(child, move |event| {
            if let LinkEvent::Closed {
                reason,
                stderr_tail,
            } = event
            {
                let _ = tx.send((reason, stderr_tail));
            }
        })
        .unwrap();

        let (release, _) = listener.accept().unwrap();
        let (reason, stderr_tail) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Codex link must emit Closed promptly even when stderr stays open");
        assert_eq!(reason, "Codex closed its output");
        assert!(
            stderr_tail
                .iter()
                .any(|line| line.contains("codex helper diagnostic")),
            "expected captured stderr line, got {stderr_tail:?}"
        );
        // Release the detached grandchild now that Closed was observed.
        drop(release);
    }

    #[test]
    fn child_exited_unreaped_detects_exit_even_while_grandchild_holds_stdout() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & exit 0"])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !crate::links::child_exited_unreaped(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for exited child"
            );
            thread::sleep(Duration::from_millis(20));
        }
        // WNOWAIT kept the direct child unreaped, so group kill + child.wait() still succeed.
        unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        let status = child.wait().unwrap();
        assert!(status.success());
    }
}
