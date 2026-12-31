use super::{Adapter, Error, Profile, Result};
use std::{
    ffi::OsStr,
    io::{Read as _, Write as _},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt as _},
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[path = "../../../../src/opencode_host_protocol.rs"]
mod protocol;

/// Owns the gateway helper, stock process group, and attested route adapter.
/// Starting or dropping this value may wait for I/O and belongs on a worker.
pub struct Hosted {
    pub adapter: Adapter,
    _process: Process,
    /// Lets this route's sessions use the OX tools until the route closes.
    _tools: Option<ox_desk_core::helper_identity::Credential>,
}

impl Hosted {
    /// The private process group of the helper and the stock server it runs.
    pub fn process_group(&self) -> u32 {
        self._process.child.id()
    }

    /// `stock_clients` is the operator's options file (`stock_options::file`);
    /// `None` starts OpenCode without options.
    pub fn start(
        ox: &Path,
        profile: Profile,
        path: &OsStr,
        stock_clients: Option<&Path>,
    ) -> Result<Self> {
        if !ox.is_absolute() {
            return Err(Error::InvalidInput(
                "OpenCode host helper must have an absolute path",
            ));
        }
        let (control, peer) = UnixStream::pair()?;
        control.set_write_timeout(Some(Duration::from_secs(5)))?;
        control.set_read_timeout(Some(Duration::from_secs(35)))?;
        let options = ox_desk_core::stock_options::Options::load(stock_clients, "opencode")?;
        let mut cmd = Command::new(ox);
        cmd.arg(protocol::COMMAND)
            .current_dir(profile.owner().project())
            .env("PATH", path)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .process_group(0);
        options.forward_environment(&mut cmd)?;
        if profile.ephemeral {
            cmd.env_remove("OX_HOST_LIFETIME_SOCKET")
                .env_remove("OX_WORKER_SESSION");
        }
        let child = cmd.spawn()?;
        let mut process = Process { child, control };
        let credential = tools_credential(&profile)?;
        let request = protocol::Launch {
            profile: profile.root().to_owned(),
            model: profile.owner().billing_alias().to_owned(),
            tools: credential
                .as_ref()
                .map(|(socket, credential)| protocol::Tools {
                    socket: socket.into(),
                    token: credential.environment().1.to_owned(),
                }),
            args: options.args,
        };
        process.control.write_all(&protocol::frame(&request)?)?;
        let mut header = [0; 4];
        process.control.read_exact(&mut header)?;
        let mut bytes = vec![0; protocol::payload_size(header)?];
        process.control.read_exact(&mut bytes)?;
        let reply: protocol::Ready = serde_json::from_slice(&bytes)?;
        let adapter = Adapter::connect(profile, reply.address, reply.password)?;
        Ok(Self {
            adapter,
            _process: process,
            _tools: credential.map(|(_, credential)| credential),
        })
    }
}

/// The OX tools reach the host through its lifetime socket, as an
/// Antigravity session's do. A host started without one offers none.
pub(super) fn tools_credential(
    profile: &Profile,
) -> Result<Option<(String, ox_desk_core::helper_identity::Credential)>> {
    if profile.ephemeral {
        return Ok(None);
    }
    let Some(socket) = std::env::var("OX_HOST_LIFETIME_SOCKET").ok() else {
        return Ok(None);
    };
    let owner = profile.owner();
    let scope = ox_desk_core::host_protocol::Scope {
        project: owner.project().canonicalize()?,
        route: ox_desk_core::runtime::Runtime::OpenCode
            .route(Some(owner.billing_alias().to_owned())),
    };
    Ok(Some((
        socket,
        ox_desk_core::helper_identity::Credential::route(scope)?,
    )))
}

struct Process {
    child: Child,
    control: UnixStream,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.control.shutdown(Shutdown::Both);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
        // SAFETY: this PID is the private group leader we created and has not
        // been reaped. Unlike a single-process kill, this includes the server.
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.child.wait();
    }
}
