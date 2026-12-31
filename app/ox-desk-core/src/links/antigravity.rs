//! Google's Antigravity CLI speaks ACP JSON-RPC over newline-delimited stdio.
use crate::runtime::RequestId;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::OsStr,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

#[derive(Debug)]
pub enum Event {
    Reply {
        id: i64,
        result: Result<Value, String>,
    },
    Update(Value),
    Permission {
        id: RequestId,
        params: Value,
    },
    Closed(String),
}

pub struct Link {
    writes: mpsc::Sender<Outgoing>,
    close: mpsc::Sender<Closing>,
}

enum Outgoing {
    Frame(Value),
    CloseStdin,
}

enum Closing {
    OutputClosed,
    Failed(String),
    Dropped,
}

/// Resolve before changing cwd so a checkout cannot supply the executable via a relative PATH.
pub fn executable(path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("agy"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

const STDERR_LINES: usize = 12;
const STDERR_LINE_CHARS: usize = 512;

/// Inherit the user's host environment cleanly like stock `agy`, stripping only
/// OX host IPC/control variables, relay/gateway secrets, and OX-managed/native
/// provider credentials so sign-in tokens and API keys never leak into the stock
/// subprocess.
fn strip_managed_env(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|name| name.starts_with("OX_HOST_"))
        {
            command.env_remove(key);
        }
    }
    for key in [
        "OX_HOST_LIFETIME_SOCKET",
        "OX_HOST_HELPER_TOKEN",
        "OX_HOST_PARENT_LEASE",
        "OX_HOST_STOCK_ENV",
        "OX_HOST_WORKER_ROUTE",
        "OX_HOST_WORKER_PARENT",
        "OX_WORKER_SESSION",
        "OX_MEMORY_MAX_SENSITIVITY",
        "CODEOX_TOKEN",
        "OX_GATEWAY_KEY",
        "BRAVE_API_KEY",
        "BRAVE_SEARCH_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_FOUNDRY_API_KEY",
        "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
        "ANTHROPIC_AWS_API_KEY",
        "AWS_BEARER_TOKEN_BEDROCK",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
        "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
        "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
        "CLAUDE_CODE_GATEWAY_TOKEN",
        "OPENROUTER_API_KEY",
        "OPENCODE_API_KEY",
    ] {
        command.env_remove(key);
    }
}

/// The stock CLI in `directory` with a session's environment and no arguments.
/// `extra_strip` holds the credential names OX manages
/// (`ports::ox::managed_credential_env_keys`); they are removed before the
/// stock-client environment options apply.
fn stock_command(
    path: &OsStr,
    directory: &Path,
    options: &crate::stock_options::Options,
    extra_strip: &[String],
) -> io::Result<Command> {
    let program = executable(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Install the Google Antigravity CLI (agy) on this host",
        )
    })?;
    let mut command = Command::new(program);
    strip_managed_env(&mut command);
    for key in extra_strip {
        command.env_remove(key);
    }
    options.apply_environment(&mut command)?;
    command.current_dir(directory).env("PATH", path);
    Ok(command)
}

/// Private turns never start the ACP store, its session index or its worker
/// gateway. Use a disposable agent definition, with independent permission
/// denials for clients that still register built-in tools in print mode.
pub(crate) fn configure_private_turn(
    cmd: &mut Command,
    temp: &Path,
    model: &str,
    instructions: &str,
) -> io::Result<()> {
    let root = temp.join(".agents");
    std::fs::create_dir_all(root.join("agents"))?;
    std::fs::write(
        root.join("agents/ox-review.md"),
        format!(
            "---\nname: ox-review\ndescription: Answer from supplied material only.\nexcludeDefaultComponents: true\ntools: []\n---\n{instructions}\n"
        ),
    )?;
    let hooks = serde_json::json!({"ox-review":{"PreToolUse":[{
        "matcher":".*", "hooks":[{"type":"command","command":r#"printf '%s' '{"decision":"deny","reason":"Text-only review"}'"#}]
    }]}});
    std::fs::write(root.join("hooks.json"), serde_json::to_vec(&hooks)?)?;
    cmd.args(["--agent", "ox-review"]);
    cmd.args([
                "--no-server",
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--settings",
                r#"{"toolPermission":"strict","permissions":{"deny":["read_file(*)","write_file(*)","read_url(*)","execute_url(*)","command(*)","mcp(*)"]}}"#,
            ]);
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }
    Ok(())
}

fn command_with(
    path: &OsStr,
    project: &Path,
    yolo: bool,
    options: &crate::stock_options::Options,
    extra_strip: &[String],
) -> io::Result<Command> {
    let mut command = stock_command(path, project, options, extra_strip)?;
    command.arg("acp").args(&options.args);
    // Antigravity's bypass switch applies to the entire process, independently of its ACP mode.
    if yolo {
        command.arg("--dangerously-skip-permissions");
    }
    Ok(command)
}

/// The stock CLI with a session's environment, for one of its own headless
/// commands such as `/usage`. `extra_strip` is what a session launch strips
/// (`ports::ox::managed_credential_env_keys`). The caller adds the arguments.
/// `stock_clients` is the operator's options file (`stock_options::file`).
pub fn usage_command(
    path: &OsStr,
    directory: &Path,
    extra_strip: &[String],
    stock_clients: Option<&Path>,
) -> io::Result<Command> {
    let options = crate::stock_options::Options::load(stock_clients, "antigravity")?;
    stock_command(path, directory, &options, extra_strip)
}

impl Link {
    /// `stock_clients` is the operator's options file (`stock_options::file`);
    /// `None` launches `agy` without options.
    pub fn spawn(
        path: &OsStr,
        project: &Path,
        yolo: bool,
        extra_strip: &[String],
        stock_clients: Option<&Path>,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let options = crate::stock_options::Options::load(stock_clients, "antigravity")?;
        let command = command_with(path, project, yolo, &options, extra_strip)?;
        Self::from_command(command, deliver)
    }

    fn from_command(
        mut command: Command,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut input = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (writes, messages) = mpsc::channel::<Outgoing>();
        let (close, closing) = mpsc::channel();
        let deliver = Arc::new(deliver);

        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(STDERR_LINES)));
        let stderr_capture = Arc::clone(&stderr_tail);
        let (stderr_done_tx, stderr_done_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut raw = Vec::new();
            while read_bounded_stderr_line(&mut reader, &mut raw) {
                let text = String::from_utf8_lossy(&raw);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let bounded: String = trimmed.chars().take(STDERR_LINE_CHARS).collect();
                let mut tail = stderr_capture.lock().unwrap_or_else(|e| e.into_inner());
                if tail.len() == STDERR_LINES {
                    tail.pop_front();
                }
                tail.push_back(bounded);
            }
            let _ = stderr_done_tx.send(());
        });

        let output_event = deliver.clone();
        let read_close = close.clone();
        let response_writer = writes.clone();
        thread::spawn(move || {
            let result = read_messages(&mut output, &response_writer, output_event.as_ref());
            let reason = result.map_or_else(
                |e| Closing::Failed(e.to_string()),
                |()| Closing::OutputClosed,
            );
            let _ = read_close.send(reason);
        });

        let write_close = close.clone();
        thread::spawn(move || {
            while let Ok(Outgoing::Frame(value)) = messages.recv() {
                if let Err(e) = write_message(&mut input, &value) {
                    let _ =
                        write_close.send(Closing::Failed(format!("Antigravity input closed: {e}")));
                    break;
                }
            }
        });

        thread::spawn(move || {
            let ended = loop {
                match closing.recv_timeout(Duration::from_secs(2)) {
                    Ok(ended) => break ended,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break Closing::Dropped,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if super::child_exited_unreaped(child.id()) {
                            break Closing::OutputClosed;
                        }
                    }
                }
            };
            let group = -(child.id() as i32);
            let grace = Duration::from_millis(250);
            if matches!(ended, Closing::Dropped) {
                // ACP agents can finalize their session when stdin closes.
                thread::sleep(grace);
            }
            // Keep the direct child unreaped through both signals, so the process group ID
            // cannot be recycled while tools and other children are being shut down.
            unsafe { libc::kill(group, libc::SIGTERM) };
            thread::sleep(grace);
            unsafe { libc::kill(group, libc::SIGKILL) };
            let status = child.wait();
            let _ = stderr_done_rx.recv_timeout(grace);
            let diagnostics: Vec<String> = stderr_tail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect();
            let mut reason = match ended {
                Closing::Dropped => return,
                Closing::Failed(reason) => reason,
                Closing::OutputClosed => match status {
                    Ok(status) if status.success() => "Antigravity closed its output".into(),
                    Ok(status) => format!("Antigravity closed its output ({status})"),
                    Err(e) => format!("Antigravity closed its output: {e}"),
                },
            };
            if !diagnostics.is_empty() {
                reason.push('\n');
                reason.push_str(&diagnostics.join("\n"));
            }
            deliver(Event::Closed(reason));
        });

        Ok(Self { writes, close })
    }

    pub fn request(&self, id: i64, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.writes,
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
        )
    }

    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.writes,
            json!({"jsonrpc":"2.0", "method":method, "params":params}),
        )
    }

    pub fn reply(&self, id: &RequestId, result: Value) -> io::Result<()> {
        send(
            &self.writes,
            json!({"jsonrpc":"2.0", "id":id, "result":result}),
        )
    }

    pub fn unsupported(&self, id: &RequestId) -> io::Result<()> {
        send(&self.writes, method_not_found(json!(id)))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.close.send(Closing::Dropped);
        let _ = self.writes.send(Outgoing::CloseStdin);
    }
}

fn send(writes: &mpsc::Sender<Outgoing>, value: Value) -> io::Result<()> {
    writes
        .send(Outgoing::Frame(value))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Antigravity writer closed"))
}

fn write_message(mut writer: impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn method_not_found(id: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method not found"}})
}

fn read_messages(
    mut output: impl BufRead,
    writes: &mpsc::Sender<Outgoing>,
    deliver: impl Fn(Event),
) -> io::Result<()> {
    const FRAME_LIMIT: u64 = 64 * 1024 * 1024;
    const RETAIN_BUFFER_MAX: usize = 256 * 1024;
    const RETAIN_BUFFER_TARGET: usize = 64 * 1024;
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if bytes.capacity() > RETAIN_BUFFER_MAX {
            bytes.shrink_to(RETAIN_BUFFER_TARGET);
        }
        let count = output
            .by_ref()
            .take(FRAME_LIMIT + 1)
            .read_until(b'\n', &mut bytes)?;
        if count == 0 {
            return Ok(());
        }
        if count as u64 > FRAME_LIMIT {
            return Err(io::Error::other(
                "Antigravity output exceeded the ACP frame limit",
            ));
        }
        let message = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::other(format!("Invalid Antigravity ACP JSON: {e}")))?;
        read_message(message, writes, &deliver)?;
    }
}

fn read_message(
    mut message: Value,
    writes: &mpsc::Sender<Outgoing>,
    deliver: impl Fn(Event),
) -> io::Result<()> {
    let invalid = || io::Error::other("Invalid Antigravity ACP message");
    let fields = message.as_object_mut().ok_or_else(invalid)?;
    if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid());
    }
    let id = fields.remove("id");
    if let Some(method) = fields.remove("method") {
        let params = fields.remove("params").unwrap_or(Value::Null);
        return match (method.as_str().ok_or_else(invalid)?, id) {
            ("session/update", None) => {
                deliver(Event::Update(params));
                Ok(())
            }
            ("session/request_permission", Some(id)) if !id.is_null() => {
                let id = serde_json::from_value(id).map_err(|_| invalid())?;
                deliver(Event::Permission { id, params });
                Ok(())
            }
            // A null ID cannot identify a permission prompt in OX. Cancel it on the wire.
            ("session/request_permission", Some(id)) => send(
                writes,
                json!({
                    "jsonrpc":"2.0", "id":id, "result":{"outcome":{"outcome":"cancelled"}}
                }),
            ),
            (_, Some(id)) => send(writes, method_not_found(id)),
            (_, None) => Ok(()),
        };
    }

    let result = match (fields.remove("result"), fields.remove("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => {
            let code = error["code"].as_i64().ok_or_else(invalid)?;
            let message = error["message"].as_str().ok_or_else(invalid)?;
            Err(format!("Antigravity ACP error {code}: {message}"))
        }
        _ => return Err(invalid()),
    };
    // All OX requests use integer IDs. Uncorrelated protocol errors use a null ID.
    let Some(id) = id.and_then(|v| v.as_i64()) else {
        return Err(io::Error::other(
            result.err().unwrap_or_else(|| invalid().to_string()),
        ));
    };
    deliver(Event::Reply { id, result });
    Ok(())
}

const STDERR_LINE_LIMIT: u64 = 16 * 1024;

/// Read up to `STDERR_LINE_LIMIT` bytes of one stderr line, discarding any
/// trailing bytes of an overlong line so a single huge line cannot grow memory
/// and invalid UTF-8 never closes the stderr drain early.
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

    #[test]
    fn acp_subprocess_preserves_wire_order_and_request_ids() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            r#"
import json, os, sys
def receive():
    message = json.loads(sys.stdin.readline())
    assert message.pop('jsonrpc') == '2.0'
    return message
def send(**message):
    print(json.dumps(dict(jsonrpc='2.0', **message)), flush=True)

assert receive() == {'id': 42, 'method': 'initialize', 'params': {'protocolVersion': 1}}
send(id=42, result={'protocolVersion': 1})
send(id=11, method='terminal/create', params={})
assert receive() == {'id': 11, 'error': {'code': -32601, 'message': 'Method not found'}}
send(method='unused/notification', params={})
send(method='session/update', params={'sessionId': 's'})
send(id='ask:1', method='session/request_permission', params={'sessionId': 's'})
assert receive() == {'id': 'ask:1', 'result': {'outcome': {'outcome': 'selected', 'optionId': 'allow'}}}
assert receive() == {'method': 'session/cancel', 'params': {'sessionId': 's'}}
send(id=43, error={'code': -32000, 'message': 'Authentication required'})
print('Startup auth failed: login required', file=sys.stderr)
os._exit(29)
"#,
        ]);
        let (sender, receiver) = mpsc::channel();
        let link = Link::from_command(command, move |event| sender.send(event).unwrap()).unwrap();
        let next = || receiver.recv_timeout(Duration::from_secs(5)).unwrap();

        link.request(42, "initialize", json!({"protocolVersion": 1}))
            .unwrap();
        assert!(
            matches!(next(), Event::Reply { id: 42, result: Ok(value) } if value["protocolVersion"] == 1)
        );
        assert!(matches!(next(), Event::Update(params) if params["sessionId"] == "s"));
        let Event::Permission { id, params } = next() else {
            panic!("expected a permission request")
        };
        assert_eq!(id, RequestId::Text("ask:1".into()));
        assert_eq!(params["sessionId"], "s");
        link.reply(
            &id,
            json!({"outcome":{"outcome":"selected","optionId":"allow"}}),
        )
        .unwrap();
        link.notify("session/cancel", json!({"sessionId":"s"}))
            .unwrap();
        assert!(
            matches!(next(), Event::Reply { id: 43, result: Err(error) } if error == "Antigravity ACP error -32000: Authentication required")
        );
        assert!(
            matches!(next(), Event::Closed(reason) if reason == "Antigravity closed its output (exit status: 29)\nStartup auth failed: login required")
        );
    }

    #[test]
    fn stderr_capture_keeps_a_bounded_rolling_tail() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            r#"
import os, sys
for i in range(20):
    print(f"diag-{i:02d}-" + "x" * 600, file=sys.stderr)
os._exit(7)
"#,
        ]);
        let (sender, receiver) = mpsc::channel();
        let _link = Link::from_command(command, move |event| sender.send(event).unwrap()).unwrap();
        let Event::Closed(reason) = receiver.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected close event");
        };
        let mut lines = reason.lines();
        assert_eq!(
            lines.next(),
            Some("Antigravity closed its output (exit status: 7)")
        );
        let captured: Vec<&str> = lines.collect();
        assert_eq!(captured.len(), STDERR_LINES);
        assert!(captured[0].starts_with("diag-08-"));
        assert!(captured[STDERR_LINES - 1].starts_with("diag-19-"));
        assert!(
            captured
                .iter()
                .all(|line| line.chars().count() <= STDERR_LINE_CHARS)
        );
    }

    #[test]
    fn agy_inherits_host_env_strips_managed_keys_and_applies_stock_options() {
        let skipped = tempfile::tempdir().unwrap();
        let trusted = tempfile::tempdir().unwrap();
        std::fs::write(skipped.path().join("agy"), "no execute permission").unwrap();
        let binary = trusted.path().join("agy");
        std::fs::write(&binary, "executable placeholder").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([Path::new("."), skipped.path(), trusted.path()]).unwrap();

        let managed_keys = vec![
            "CUSTOM_PROVIDER_SECRET".to_owned(),
            "SEARCH_SECRET_KEY".to_owned(),
        ];

        let options: crate::stock_options::Options = serde_json::from_value(json!({
            "args": ["--verbose"],
            "env": {
                "GOOGLE_CLOUD_PROJECT": "demo-proj",
                "GEMINI_API_KEY": "must-not-override"
            }
        }))
        .unwrap();
        let cmd = command_with(&path, skipped.path(), false, &options, &managed_keys).unwrap();
        assert_eq!(cmd.get_program(), binary);
        assert_eq!(cmd.get_current_dir(), Some(skipped.path()));
        assert!(cmd.get_args().eq(["acp", "--verbose"]));

        // Verify env_clear() was NOT used: only specific managed/secret vars are removed.
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(
            envs.contains(&(
                OsStr::new("GOOGLE_CLOUD_PROJECT"),
                Some(OsStr::new("demo-proj"))
            )),
            "{envs:?}"
        );
        for stripped in [
            "OX_HOST_LIFETIME_SOCKET",
            "OX_HOST_HELPER_TOKEN",
            "CODEOX_TOKEN",
            "OX_GATEWAY_KEY",
            "BRAVE_API_KEY",
            "GEMINI_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
            "CLAUDE_CODE_GATEWAY_TOKEN",
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
            "ANTHROPIC_AWS_API_KEY",
            "AWS_BEARER_TOKEN_BEDROCK",
            "CUSTOM_PROVIDER_SECRET",
            "SEARCH_SECRET_KEY",
        ] {
            assert!(
                envs.contains(&(OsStr::new(stripped), None)),
                "{stripped} must be removed"
            );
        }
        // Host proxy/tooling variables are never explicitly removed.
        for preserved in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "SSH_AUTH_SOCK",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "GOPATH",
            "KUBECONFIG",
            "DOCKER_HOST",
        ] {
            assert!(
                !envs.contains(&(OsStr::new(preserved), None)),
                "{preserved} must not be stripped"
            );
        }

        let bypass = command_with(
            &path,
            skipped.path(),
            true,
            &crate::stock_options::Options::default(),
            &[],
        )
        .unwrap();
        assert!(
            bypass
                .get_args()
                .eq(["acp", "--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn bounded_stderr_tolerates_non_utf8_and_huge_lines() {
        let mut input = Vec::new();
        input.extend_from_slice(b"bad \xff\xfe bytes\n");
        input.extend_from_slice(&vec![b'a'; (STDERR_LINE_LIMIT as usize) + 512]);
        input.extend_from_slice(b"\nafter\n");
        let mut reader = BufReader::new(input.as_slice());
        let mut raw = Vec::new();
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert!(String::from_utf8_lossy(&raw).contains("bad "));
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert_eq!(raw.len(), STDERR_LINE_LIMIT as usize);
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert_eq!(raw, b"after\n");
        assert!(!read_bounded_stderr_line(&mut reader, &mut raw));
    }
}
