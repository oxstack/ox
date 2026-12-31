//! The host drops the peer socket even on SIGKILL. Each host-owned OX helper
//! is its group's leader and terminates that group if the owner disappears.
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::{Duration, Instant},
};
static LEASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
const PARENT_LEASE: &str = "OX_HOST_PARENT_LEASE";
const ENDPOINT: &str = "OX_HOST_LIFETIME_SOCKET";
const MAX_WORKER_REPLY_BYTES: usize = 16 * 1024 * 1024;

fn request(addr: &std::ffi::OsStr, body: Value) -> io::Result<UnixStream> {
    let mut socket = UnixStream::connect(Path::new(addr))?;
    socket.set_read_timeout(Some(Duration::from_secs(4)))?;
    socket.set_write_timeout(Some(Duration::from_secs(4)))?;
    write_frame(&mut socket, &body)?;
    let mut ack = [0];
    socket.read_exact(&mut ack)?;
    if ack[0] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The session host refused this OX helper.",
        ));
    }
    Ok(socket)
}
/// The ACP-launched process only bridges stdio. The trusted host launches
/// the MCP implementation with its own provider configuration and credentials.
pub(crate) fn antigravity_mcp_proxy() -> io::Result<u8> {
    let endpoint = env::var_os(ENDPOINT)
        .ok_or_else(|| io::Error::other("Missing OX session host endpoint"))?;
    let token = env::var("OX_HOST_HELPER_TOKEN")
        .map_err(|_| io::Error::other("Missing OX session credential"))?;
    let mut socket = request(&endpoint, json!({"type":"antigravity_mcp","token":token}))?;
    socket.set_read_timeout(None)?;
    socket.set_write_timeout(None)?;
    let mut input = socket.try_clone()?;
    thread::Builder::new()
        .name("ox-mcp-input".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut input);
            let _ = input.shutdown(std::net::Shutdown::Write);
        })?;
    let mut output = io::stdout().lock();
    let mut buffer = [0; 8192];
    loop {
        let len = socket.read(&mut buffer)?;
        if len == 0 {
            return Ok(0);
        }
        output.write_all(&buffer[..len])?;
        // The peer may wait for this response before sending anything else.
        output.flush()?;
    }
}

pub(crate) fn supervise() -> io::Result<()> {
    let Some(addr) = env::var_os(ENDPOINT) else {
        return Ok(());
    };
    if unsafe { libc::getpgrp() != libc::getpid() } {
        return Ok(());
    } // internal probes can share the launch group.
    let id = crate::random_token().map_err(|e| io::Error::other(e.to_string()))?;
    let mut socket = request(
        &addr,
        json!({"type":"lease","id":id,"parent":env::var(PARENT_LEASE).ok()}),
    )?;
    LEASE
        .set(id)
        .map_err(|_| io::Error::other("This helper already has a host lease"))?;
    socket.set_read_timeout(None)?;
    thread::Builder::new()
        .name("ox-host-lifetime".into())
        .spawn(move || {
            let _ = socket.read_exact(&mut [0u8; 1]);
            // Signal this helper's private group. No PID comes from disk or input.
            unsafe {
                libc::kill(0, libc::SIGKILL);
            }
        })?;
    Ok(())
}
pub(crate) fn hosted() -> bool {
    env::var_os(ENDPOINT).is_some()
}

/// This helper's own lease id, once `supervise` has registered it with the host.
pub(crate) fn own_lease() -> Option<&'static str> {
    LEASE.get().map(String::as_str)
}

/// Lets a helper this process starts register under this helper's lease, so the
/// host retires it when this helper goes. Only a hosted helper with a lease passes it.
pub(crate) fn set_parent_lease(command: &mut tokio::process::Command) {
    set_parent_lease_from(command, hosted(), own_lease());
}

fn set_parent_lease_from(command: &mut tokio::process::Command, hosted: bool, lease: Option<&str>) {
    if let (true, Some(lease)) = (hosted, lease) {
        command.env(PARENT_LEASE, lease);
    }
}

pub(crate) fn isolate_stock(command: &mut tokio::process::Command) {
    if hosted()
        && let Ok(json) = std::env::var("OX_HOST_STOCK_ENV")
        && let Ok(values) =
            serde_json::from_str::<std::collections::BTreeMap<String, String>>(&json)
    {
        for (key, value) in values {
            // A launcher's explicit removals and relay settings always win.
            if !key.starts_with("OX_")
                && !key.is_empty()
                && !key.contains(['=', '\0'])
                && !value.contains('\0')
                && !command.as_std().get_envs().any(|(k, _)| k == key.as_str())
            {
                command.env(key, value);
            }
        }
    }
    strip_control_env(command);
}

pub(crate) fn strip_control_env(command: &mut tokio::process::Command) {
    for key in [
        "OX_HOST_STOCK_ENV",
        ENDPOINT,
        "OX_HOST_HELPER_TOKEN",
        PARENT_LEASE,
        "OX_HOST_WORKER_ROUTE",
        "OX_HOST_WORKER_PARENT",
    ] {
        command.env_remove(key);
    }
}

/// A gateway's way to the session host, if one serves this launch. A helper the
/// host started uses its private lifetime endpoint. Any other helper, such as
/// `ox claude` in a terminal, uses the per-user host socket when a host is running.
pub(crate) enum HostLink {
    Hosted {
        addr: std::ffi::OsString,
        scope: Value,
    },
    External {
        socket: std::path::PathBuf,
    },
}

/// Private reporting channel for one native memory operation. Opening or using
/// it is best effort so older hosts and terminal agents still use memory.
pub(crate) struct MemoryReceipt(UnixStream);

impl MemoryReceipt {
    pub(crate) async fn begin(cwd: &Path, thread: Option<&str>) -> Option<Self> {
        let lease = own_lease()?;
        let Some(HostLink::Hosted { addr, scope }) =
            HostLink::find(cwd, crate::provider::WorkersHost::Never).ok()?
        else {
            return None;
        };
        let parent = env::var("OX_HOST_WORKER_PARENT")
            .ok()
            .or_else(|| thread.map(str::to_owned));
        tokio::task::spawn_blocking(move || {
            let socket = request(
                &addr,
                json!({"type":"memory_receipt","token":env::var("OX_HOST_HELPER_TOKEN").ok()?,"scope":scope,"parent":parent,"lease":lease}),
            )
            .ok()?;
            Some(Self(socket))
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) fn finish(mut self, receipt: ox_memory::Receipt) {
        let _ = write_frame(&mut self.0, &receipt);
    }
}

fn write_frame(socket: &mut UnixStream, value: &impl serde::Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(value)?;
    socket.write_all(&(body.len() as u32).to_be_bytes())?;
    socket.write_all(&body)
}

impl HostLink {
    /// `policy` applies only to a helper the host did not start: a helper the host
    /// runs always hands its workers to that host.
    pub(crate) fn find(
        cwd: &Path,
        policy: crate::provider::WorkersHost,
    ) -> Result<Option<Self>, String> {
        if let Some(addr) = env::var_os(ENDPOINT) {
            if LEASE.get().is_none() {
                return Err("This OX worker gateway is not attached to a live host".into());
            }
            let project = cwd.canonicalize().map_err(|e| e.to_string())?;
            let route: Value = serde_json::from_str(
                &env::var("OX_HOST_WORKER_ROUTE")
                    .map_err(|_| "This helper is not attached to a host billing route")?,
            )
            .map_err(|e| e.to_string())?;
            return Ok(Some(Self::Hosted {
                addr,
                scope: json!({"project": project, "route": route}),
            }));
        }
        if policy == crate::provider::WorkersHost::Never {
            return Ok(None);
        }
        let socket = host_socket();
        Ok(socket
            .filter(|s| UnixStream::connect(s).is_ok())
            .map(|socket| Self::External { socket }))
    }

    /// Send one launch (`call` is None) or parent call and wait for the host's answer.
    /// `thread` is the calling native thread reported by the stock client in the
    /// MCP request metadata. A session-scoped helper's own session takes precedence.
    pub(crate) async fn send(
        self,
        launch: String,
        caller: Value,
        thread: Option<String>,
        start: Option<Value>,
        call: Option<Value>,
    ) -> Result<Value, String> {
        let hint = env::var("OX_HOST_WORKER_PARENT").ok().or(thread);
        let needs_host_lookup = call.as_ref().is_some_and(|c| {
            matches!(
                c["op"].as_str(),
                Some("read_thread" | "list_hosts" | "routine" | "host_shell")
            )
        });
        let secret_request = call.as_ref().is_some_and(|c| c["op"] == "request_secret");
        let linked_routine = call
            .as_ref()
            .is_some_and(|c| c["op"] == "routine" && !c["host"].is_null());
        let routine = call.as_ref().is_some_and(|c| c["op"] == "routine");
        let wait = Duration::from_secs(if secret_request {
            115
        } else if linked_routine {
            85
        } else if start.is_some() {
            80
        } else if needs_host_lookup {
            50
        } else {
            15
        });
        let placement = start.as_ref().is_some_and(|s| {
            !s["placement"].is_null()
                || !s["needs"].is_null()
                || s["host"]
                    .as_str()
                    .is_some_and(|h| h == "auto" || h.starts_with("label:"))
        });
        let explicit_parent = start
            .as_ref()
            .is_some_and(|s| s["host"] == "parent" && !placement);
        let update =
            "Update the parent OX host to choose a worker host by requirements or project rules.";
        tokio::task::spawn_blocking(move || match self {
            Self::Hosted { addr, scope } => {
                let mut start = start;
                if (placement || explicit_parent)
                    && request(&addr, json!({"type":"worker_placement"})).is_err()
                {
                    if placement {
                        return Err(update.into());
                    }
                    if let Some(v) = start.as_mut().and_then(Value::as_object_mut) {
                        v.remove("host");
                    }
                }
                let token = env::var("OX_HOST_HELPER_TOKEN").map_err(|_| "Missing hosted helper credential")?;
                let body = match (start, call) {
                    (Some(mut start), _) => {
                        start["parent"] = hint.unwrap_or_default().into();
                        json!({"type":"launch","token":token,"scope":scope,"launch":launch,"start":start})
                    }
                    (None, call) => json!({"type":"call","token":token,"scope":scope,"launch":launch,
                        "parent":hint,"call":call}),
                };
                let mut socket =
                    UnixStream::connect(Path::new(&addr)).map_err(|e| e.to_string())?;
                socket
                    .set_read_timeout(Some(wait))
                    .map_err(|e| e.to_string())?;
                socket
                    .set_write_timeout(Some(wait))
                    .map_err(|e| e.to_string())?;
                let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
                socket
                    .write_all(&(body.len() as u32).to_be_bytes())
                    .map_err(|e| e.to_string())?;
                socket.write_all(&body).map_err(|e| e.to_string())?;
                let mut size = [0; 4];
                socket
                    .read_exact(&mut size)
                    .map_err(|_| "The session host closed the worker request.")?;
                let n = u32::from_be_bytes(size) as usize;
                if n > MAX_WORKER_REPLY_BYTES {
                    return Err("The session host sent an oversized worker reply.".into());
                }
                let mut data = vec![0; n];
                socket.read_exact(&mut data).map_err(|e| e.to_string())?;
                decode(serde_json::from_slice(&data).map_err(|e| e.to_string())?)
            }
            Self::External { socket } => {
                let deadline = Instant::now() + wait;
                let stream = UnixStream::connect(&socket).map_err(|e| e.to_string())?;
                stream
                    .set_read_timeout(Some(wait))
                    .map_err(|e| e.to_string())?;
                stream
                    .set_write_timeout(Some(wait))
                    .map_err(|e| e.to_string())?;
                let id = format!(
                    "worker-{}",
                    crate::random_token().map_err(|e| e.to_string())?
                );
                let frame = match (start, call) {
                    (Some(start), _) => {
                        json!({"type":"worker_launch","id":id,"caller":caller,"start":start})
                    }
                    (None, call) => {
                        json!({"type":"worker_call","id":id,"caller":caller,"call":call})
                    }
                };
                let hello = json!({"type": "hello", "version": crate::ps::PROTOCOL_VERSION});
                let mut reader = io::BufReader::new(stream);
                reader
                    .get_mut()
                    .write_all(format!("{hello}\n").as_bytes())
                    .map_err(|e| e.to_string())?;
                let mut buf = Vec::new();
                let has_verified_level = caller.get("verified_level").is_some();
                let mut frame = frame;
                if placement || explicit_parent || routine || secret_request || has_verified_level {
                    let hello = read_bounded_line(&mut reader, &mut buf, deadline)
                        .map_err(|e| e.to_string())?;
                    if !hello {
                        return Err("The session host closed the worker request.".into());
                    }
                    let hello: Value = serde_json::from_slice(&buf).map_err(|e| e.to_string())?;
                    if hello["type"] != "hello" {
                        return Err(hello["message"]
                            .as_str()
                            .unwrap_or("The session host did not return a hello.")
                            .to_owned());
                    }
                    let supports = |capability| {
                        hello["capabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.iter().any(|c| c == capability))
                    };
                    if secret_request && !supports("secret_request") {
                        return Err("Update the OX session host to request secrets securely.".into());
                    }
                    if routine && !supports("routines") {
                        return Err("Update the OX session host to manage routines.".into());
                    }
                    if routine
                        && !supports("multi_stage_routines")
                        && frame["call"]["request"]["definition"]["steps"]
                            .as_array()
                            .is_some_and(|steps| !steps.is_empty())
                    {
                        return Err("Update the OX session host to save routine steps.".into());
                    }
                    let supports_gates = supports("routine_gates");
                    if routine && !supports_gates {
                        let req = &frame["call"]["request"];
                        if req["op"] == "save"
                            && (req["definition"]["checkout"] == "worktree"
                                || req["definition"]["gate_command"]
                                    .as_str()
                                    .is_some_and(|s| !s.trim().is_empty())
                                || !req["definition"]["gate_timeout_seconds"].is_null())
                        {
                            return Err(
                                "Update the OX session host to use routine gate commands or per-run worktrees."
                                    .into(),
                            );
                        }
                    }
                    if !supports_gates
                        && let Some(caller_obj) = frame["caller"].as_object_mut()
                    {
                        caller_obj.remove("verified_level");
                    }
                    if supports_gates
                        && hello["version"].as_u64().is_some_and(|v| v >= 13)
                        && supports("client_capabilities")
                    {
                        let declare =
                            json!({"type": "capabilities", "capabilities": ["routine_gates"]});
                        reader
                            .get_mut()
                            .write_all(format!("{declare}\n").as_bytes())
                            .map_err(|e| e.to_string())?;
                    }
                    if (placement || explicit_parent) && !supports("worker_placement") {
                        if placement {
                            return Err(update.into());
                        }
                        if let Some(s) = frame["start"].as_object_mut() {
                            s.remove("host");
                        }
                    }
                }
                let mut bytes = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
                bytes.push(b'\n');
                reader
                    .get_mut()
                    .write_all(&bytes)
                    .map_err(|e| e.to_string())?;
                loop {
                    match read_bounded_line(&mut reader, &mut buf, deadline) {
                        Ok(false) => {
                            return Err("The session host closed the worker request.".into());
                        }
                        Ok(true) => {}
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                            return Err("The session host sent an oversized worker reply.".into());
                        }
                        Err(_) => {
                            return Err(
                                "The session host did not answer the worker request.".into()
                            );
                        }
                    }
                    let Ok(frame) = serde_json::from_slice::<Value>(&buf) else {
                        continue;
                    };
                    match frame["type"].as_str() {
                        Some("worker_reply") if frame["id"] == id.as_str() => {
                            return decode(frame);
                        }
                        Some("error") if frame["id"].is_null() || frame["id"] == id.as_str() => {
                            return Err(frame["message"]
                                .as_str()
                                .unwrap_or("The session host refused the worker request.")
                                .into());
                        }
                        _ => continue,
                    }
                }
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

fn decode(reply: Value) -> Result<Value, String> {
    match reply.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
    }
}

/// Read one newline-delimited frame into `buf` up to `MAX_WORKER_REPLY_BYTES`
/// while enforcing a cumulative wall-clock `deadline` across intervening reads.
fn read_bounded_line(
    reader: &mut io::BufReader<UnixStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<bool> {
    buf.clear();
    loop {
        if reader.buffer().is_empty() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The session host did not answer in time.",
                ));
            };
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The session host did not answer in time.",
                ));
            }
            // On macOS, `setsockopt(SO_RCVTIMEO)` on a Unix socket whose peer
            // already wrote its reply and closed can return `EINVAL` even while
            // unread reply bytes remain in the kernel receive buffer. Keep the
            // earlier connect-time timeout and let `fill_buf` drain or see EOF.
            if let Err(err) = reader.get_ref().set_read_timeout(Some(remaining))
                && !matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::NotConnected
                        | io::ErrorKind::ConnectionReset
                )
            {
                return Err(err);
            }
        }
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.unwrap_or(available.len());
        if buf.len() + take > MAX_WORKER_REPLY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Oversized worker reply frame",
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take + usize::from(newline.is_some()));
        if newline.is_some() {
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(true);
        }
    }
}

/// The per-user host socket, computed exactly as the host computes it.
fn host_socket() -> Option<std::path::PathBuf> {
    crate::ps::socket_path()
}

#[cfg(test)]
mod parent_lease_tests {
    use super::*;

    fn parent_env(command: &tokio::process::Command) -> Option<String> {
        command
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == PARENT_LEASE)
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn older_host_keeps_parent_starts_and_refuses_advanced_placement() {
        use std::{io::BufRead, os::unix::net::UnixListener};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("host.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            for advanced in [false, true] {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = io::BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(
                    reader.get_mut(),
                    "{}",
                    json!({"type":"hello","capabilities":[]})
                )
                .unwrap();
                line.clear();
                let length = reader.read_line(&mut line).unwrap();
                if advanced {
                    assert_eq!(length, 0);
                    continue;
                }
                let start: Value = serde_json::from_str(&line).unwrap();
                assert!(start["start"].get("host").is_none());
                writeln!(
                    reader.get_mut(),
                    "{}",
                    json!({"type":"worker_reply","id":start["id"],"result":{"ok":true}})
                )
                .unwrap();
            }
        });
        for advanced in [false, true] {
            let target = if advanced { "auto" } else { "parent" };
            let result = HostLink::External {
                socket: path.clone(),
            }
            .send(
                "fixture".into(),
                json!({}),
                None,
                Some(json!({"host":target})),
                None,
            )
            .await;
            if advanced {
                assert!(result.unwrap_err().contains("Update the parent"));
            } else {
                assert_eq!(result.unwrap(), json!({"ok":true}));
            }
        }
        server.join().unwrap();
    }

    #[test]
    fn child_gets_own_lease_only_when_hosted() {
        let mut command = tokio::process::Command::new("ox");
        set_parent_lease_from(&mut command, true, Some("gateway-lease"));
        assert_eq!(parent_env(&command).as_deref(), Some("gateway-lease"));

        let mut unhosted = tokio::process::Command::new("ox");
        set_parent_lease_from(&mut unhosted, false, Some("gateway-lease"));
        assert_eq!(parent_env(&unhosted), None);

        let mut unleased = tokio::process::Command::new("ox");
        set_parent_lease_from(&mut unleased, true, None);
        assert_eq!(parent_env(&unleased), None);
    }

    #[test]
    fn isolate_stock_removes_parent_lease() {
        let mut command = tokio::process::Command::new("claude");
        set_parent_lease_from(&mut command, true, Some("gateway-lease"));
        isolate_stock(&mut command);
        assert_eq!(parent_env(&command), None);
    }

    #[test]
    fn read_bounded_line_enforces_cumulative_deadline_across_chatter() {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        let chatter = thread::spawn(move || {
            for _ in 0..8 {
                if writeln!(writer, "{{\"type\":\"host_status\"}}").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
        });
        let mut reader = io::BufReader::new(reader);
        let mut buf = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(120);
        let mut timed_out = false;
        for _ in 0..16 {
            match read_bounded_line(&mut reader, &mut buf, deadline) {
                Ok(true) => continue,
                Ok(false) => break,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    timed_out = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        assert!(
            timed_out,
            "cumulative deadline must expire despite periodic frames"
        );
        chatter.join().unwrap();
    }

    #[test]
    fn read_bounded_line_reads_reply_after_peer_closes() {
        let (mut writer, reader) = UnixStream::pair().unwrap();
        writeln!(writer, "{{\"type\":\"worker_reply\",\"ok\":true}}").unwrap();
        drop(writer);
        let mut reader = io::BufReader::new(reader);
        let mut buf = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(read_bounded_line(&mut reader, &mut buf, deadline).unwrap());
        assert_eq!(buf, br#"{"type":"worker_reply","ok":true}"#);
        assert!(!read_bounded_line(&mut reader, &mut buf, deadline).unwrap());
    }
}
