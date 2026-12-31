//! A private per-boot lease. A kernel close on host death also reaches children
//! supervised by an OX helper, including workers in their own process groups.
use crate::{
    engine::{Gateway, Message, Replier},
    runtime::RuntimeConfig,
    transport::same_user,
    workers::Caller,
};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, SyncSender},
    thread,
    time::Duration,
};

pub(crate) mod peers;
pub(crate) use peers::Peers;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    SessionPeerV1 {
        operation: Box<peers::Operation>,
    },
    WorkerPlacement,
    AntigravityMcp {
        token: String,
    },
    Lease {
        id: String,
        parent: Option<String>,
    },
    /// A hosted gateway asks the host to own a worker. `start.parent` carries
    /// only the helper's own session hint and is never trusted as the parent.
    Launch {
        token: String,
        scope: ox_desk_core::host_protocol::Scope,
        launch: String,
        start: ox_desk_core::origin::WorkerStart,
    },
    /// One of the parent agent's worker tools.
    Call {
        token: String,
        scope: ox_desk_core::host_protocol::Scope,
        launch: String,
        parent: Option<String>,
        call: serde_json::Value,
    },
    /// A hosted memory call reports its outcome on the same connection after
    /// receiving its turn binding. Terminal callers do not use this endpoint.
    MemoryReceipt {
        token: String,
        scope: ox_desk_core::host_protocol::Scope,
        parent: Option<String>,
        lease: String,
    },
}

pub(crate) struct Endpoint {
    pub path: PathBuf,
    listener: UnixListener,
}
impl Endpoint {
    pub(crate) fn bind(socket: &Path) -> io::Result<Self> {
        let dir = socket
            .parent()
            .ok_or_else(|| io::Error::other("Invalid socket directory"))?;
        // Only discard socket inodes left by a previous incarnation for this same host.
        let stem = socket
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("Invalid socket name"))?;
        let prefix = format!(".{stem}-lease-");
        for ent in fs::read_dir(dir)? {
            let ent = ent?;
            let name = ent.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                let m = ent.path().symlink_metadata()?;
                if m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() } {
                    fs::remove_file(ent.path())?;
                }
            }
        }
        let id = getrandom::u32().map_err(io::Error::other)?;
        let path = dir.join(format!("{prefix}{id:08x}"));
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Ok(Self { path, listener })
    }
    pub(crate) fn listen(
        &self,
        tx: SyncSender<Message>,
        runtime: RuntimeConfig,
        peers: Option<Peers>,
    ) -> io::Result<()> {
        let listener = self.listener.try_clone()?;
        let runtime = std::sync::Arc::new(runtime);
        let leases = std::sync::Arc::new(std::sync::Mutex::new(Groups::default()));
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let tx = tx.clone();
                let leases = leases.clone();
                let runtime = runtime.clone();
                let peers = peers.clone();
                thread::spawn(move || {
                    let _ = serve(socket, tx, &leases, &runtime, peers.as_ref());
                });
            }
        });
        Ok(())
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
#[derive(Default)]
struct Groups(std::collections::HashMap<String, (Option<String>, UnixStream)>);
impl Groups {
    fn register(
        &mut self,
        id: &str,
        parent: Option<String>,
        socket: &UnixStream,
    ) -> io::Result<()> {
        if id.is_empty()
            || id.len() > 128
            || self.0.contains_key(id)
            || parent.as_ref().is_some_and(|p| !self.0.contains_key(p))
        {
            return Err(io::Error::other("The launching OX process has closed"));
        }
        self.0.insert(id.to_owned(), (parent, socket.try_clone()?));
        Ok(())
    }
    fn retire(&mut self, id: &str) {
        let mut remove = vec![id.to_owned()];
        while let Some(id) = remove.pop() {
            if let Some((_, stream)) = self.0.remove(&id) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                remove.extend(
                    self.0
                        .iter()
                        .filter(|(_, (parent, _))| parent.as_ref() == Some(&id))
                        .map(|(k, _)| k.clone()),
                );
            }
        }
    }
}
fn reply(socket: &mut UnixStream, result: Result<serde_json::Value, String>) -> io::Result<()> {
    let body = serde_json::to_vec(&match result {
        Ok(value) => serde_json::json!({"result": value}),
        Err(error) => serde_json::json!({"error": error}),
    })?;
    socket.write_all(&(body.len() as u32).to_be_bytes())?;
    socket.write_all(&body)
}
/// How long the gateway waits for a slow host call: transcript loading, live
/// peer discovery, and a linked shell call, which may first wait for the
/// operator and then for output on the other host.
pub(crate) const HOST_SHELL_ANSWER_SECS: u64 = 45;
pub(crate) const SECRET_REQUEST_ANSWER_SECS: u64 = 110;

fn answer(
    socket: &mut UnixStream,
    tx: &SyncSender<Message>,
    caller: Caller,
    request: Gateway,
    seconds: u64,
) -> io::Result<()> {
    let (done, result) = mpsc::sync_channel(1);
    tx.send(Message::Gateway {
        caller,
        request: Box::new(request),
        reply: Replier::Channel(done),
    })
    .map_err(io::Error::other)?;
    let result = result
        .recv_timeout(Duration::from_secs(seconds))
        .unwrap_or_else(|_| Err("The session host did not answer in time.".into()));
    reply(socket, result)
}
/// Spawn from the host so provider credentials and OX settings stay outside
/// the Antigravity process. Once acknowledged, this connection carries MCP.
fn antigravity_mcp(
    mut socket: UnixStream,
    runtime: &RuntimeConfig,
    token: String,
) -> io::Result<()> {
    let scope = ox_desk_core::helper_identity::acp_scope(&token)?;
    socket.set_read_timeout(None)?;
    let input: OwnedFd = socket.try_clone()?.into();
    let output: OwnedFd = socket.try_clone()?.into();
    let mut child = Command::new(&runtime.ox)
        .arg("--ox-antigravity-mcp-server-v1")
        .current_dir(&scope.project)
        .env("PATH", &runtime.path)
        .env("OX_HOST_HELPER_TOKEN", token)
        .env("OX_HOST_WORKER_ROUTE", serde_json::to_string(&scope.route)?)
        .env_remove("OX_HOST_WORKER_PARENT")
        .env(
            "OX_MEMORY_MAX_SENSITIVITY",
            ox_desk_core::memory::route_sensitivity_ceiling(&scope.route).as_str(),
        )
        .stdin(input)
        .stdout(output)
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let ready = socket.write_all(&[1]);
    drop(socket);
    if ready.is_err() {
        let _ = child.kill();
    }
    child.wait()?;
    ready
}

fn serve(
    mut socket: UnixStream,
    tx: SyncSender<Message>,
    groups: &std::sync::Mutex<Groups>,
    runtime: &RuntimeConfig,
    peers: Option<&Peers>,
) -> io::Result<()> {
    same_user(&socket)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    // Worker launch tasks (up to 128 KiB) and peer messages can expand when JSON-escaped.
    match frame(&mut socket, 512 * 1024)? {
        Request::SessionPeerV1 { operation } => {
            let peer = peers
                .and_then(Peers::other)
                .ok_or_else(|| io::Error::other("No other session engine"))?;
            peer.verify(&socket)?;
            let result = peers::ask(&tx, peers::Action::Remote(*operation));
            reply(&mut socket, result)?;
        }
        Request::WorkerPlacement => socket.write_all(&[1])?,
        Request::AntigravityMcp { token } => return antigravity_mcp(socket, runtime, token),
        Request::Lease { id, parent } => {
            groups.lock().unwrap().register(&id, parent, &socket)?;
            let result = (|| {
                socket.write_all(&[1])?;
                socket.set_read_timeout(None)?;
                socket.read(&mut [0]).map(|_| ())
            })();
            groups.lock().unwrap().retire(&id);
            result?;
        }
        Request::Launch {
            token,
            scope,
            launch,
            mut start,
        } => {
            let hint = Some(std::mem::take(&mut start.parent)).filter(|p| !p.is_empty());
            let hint = ox_desk_core::helper_identity::verify(&token, &scope, hint.as_deref())?;
            let caller = Caller::Hosted {
                scope,
                hint,
                launch,
            };
            answer(&mut socket, &tx, caller, Gateway::Launch(start), 75)?;
        }
        Request::Call {
            token,
            scope,
            launch,
            parent,
            call,
        } => {
            use ox_desk_core::origin::ParentCall;

            let bound = ox_desk_core::helper_identity::verify(&token, &scope, parent.as_deref())?;
            let request = crate::workers::parent_call(call);
            // Peer tools can use the calling thread from stock MCP metadata on
            // a shared Codex app-server. The credential still fixes its scope,
            // and the actor verifies that the hinted thread has an active turn.
            let hint = if matches!(
                request,
                Ok(ParentCall::ListSessions
                    | ParentCall::MessageSession { .. }
                    | ParentCall::PrWatch { .. })
            ) {
                bound.or_else(|| parent.filter(|id| crate::workers::valid_session(id)))
            } else {
                bound
            };
            let caller = Caller::Hosted {
                scope,
                hint,
                launch,
            };
            match request.map(Gateway::Call) {
                Ok(Gateway::Call(
                    call @ (ParentCall::ListSessions | ParentCall::MessageSession { .. }),
                )) => {
                    if let Some(peer) = peers.and_then(Peers::other) {
                        reply(&mut socket, peer.route(&tx, caller, call))?;
                    } else {
                        answer(&mut socket, &tx, caller, Gateway::Call(call), 10)?;
                    }
                }
                Ok(request @ Gateway::Call(ParentCall::Routine { host: Some(_), .. })) => {
                    answer(&mut socket, &tx, caller, request, 80)?
                }
                // Transcript loading and live peer discovery can outlast a local call.
                Ok(
                    request @ Gateway::Call(
                        ox_desk_core::origin::ParentCall::ReadThread { .. }
                        | ox_desk_core::origin::ParentCall::ListHosts
                        | ox_desk_core::origin::ParentCall::HostShell { .. }
                        | ox_desk_core::origin::ParentCall::HostMaintenance { .. }
                        | ox_desk_core::origin::ParentCall::PrWatch { .. },
                    ),
                ) => answer(&mut socket, &tx, caller, request, HOST_SHELL_ANSWER_SECS)?,
                Ok(request @ Gateway::Call(ParentCall::RequestSecret { .. })) => answer(
                    &mut socket,
                    &tx,
                    caller,
                    request,
                    SECRET_REQUEST_ANSWER_SECS,
                )?,
                Ok(request) => answer(&mut socket, &tx, caller, request, 10)?,
                Err(error) => reply(&mut socket, Err(error))?,
            }
        }
        Request::MemoryReceipt {
            token,
            scope,
            parent,
            lease,
        } => {
            let parent = ox_desk_core::helper_identity::verify(&token, &scope, parent.as_deref())?;
            if !groups.lock().unwrap().0.contains_key(&lease) {
                return Ok(());
            }
            let (done, result) = mpsc::sync_channel(1);
            tx.send(Message::MemoryBegin {
                scope,
                hint: parent,
                reply: done,
            })
            .map_err(io::Error::other)?;
            let Ok(Some(turn)) = result.recv_timeout(Duration::from_secs(2)) else {
                return Ok(());
            };
            socket.write_all(&[1])?;
            socket.set_read_timeout(Some(Duration::from_secs(30)))?;
            let outcome: ox_memory::Receipt = frame(&mut socket, 512)?;
            if groups.lock().unwrap().0.contains_key(&lease)
                && !matches!(outcome, ox_memory::Receipt::Recalled { count } if count > 50)
            {
                tx.send(Message::MemoryFinish(turn, outcome))
                    .map_err(io::Error::other)?;
            }
        }
    }
    Ok(())
}

fn frame<T: serde::de::DeserializeOwned>(socket: &mut UnixStream, limit: usize) -> io::Result<T> {
    let mut size = [0; 4];
    socket.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > limit {
        return Err(io::Error::other("Worker lease frame too large"));
    }
    let mut body = vec![0; size];
    socket.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loss_of_a_helper_retires_only_its_descendants() {
        let (a, _) = UnixStream::pair().unwrap();
        let (b, mut child) = UnixStream::pair().unwrap();
        let mut groups = Groups::default();
        groups.register("root", None, &a).unwrap();
        groups.register("child", Some("root".into()), &b).unwrap();
        groups
            .register("grandchild", Some("child".into()), &a)
            .unwrap();
        groups.register("other", None, &a).unwrap();
        groups.retire("root");
        assert_eq!(child.read(&mut [0]).unwrap(), 0);
        assert_eq!(groups.0.len(), 1);
        assert!(groups.0.contains_key("other"));
        assert!(groups.register("late", Some("child".into()), &a).is_err());
    }
}
