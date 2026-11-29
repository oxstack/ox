use flume::Receiver;
use ox_desk_core::{
    host_protocol::{Client, ProjectQuery, Scope, Server, VERSION, read_frame, write_frame},
    links::LinkEvent,
    runtime::Route,
    store::{Store, replica::ReplicaTransport},
};
use ox_host_web::client::{self, Credential, Invitation, PairedClient};
use serde::Deserialize;
use std::{
    io::{self, BufReader},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

/// The saved host list type, re-exported so the screen does not reach into the
/// private credentials model.
pub(crate) use crate::credentials_store::PairedHost;

pub(crate) fn cached_client() -> io::Result<Option<(String, String, PairedClient)>> {
    let credential = crate::credentials::load()?;
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    eprintln!("OX Mobile Keychain lookup succeeded");
    credential
        .as_ref()
        .map(|(pairing, credential)| {
            paired_client(credential).map(|(origin, client)| (pairing.clone(), origin, client))
        })
        .transpose()
}

fn paired_client(credential: &Credential) -> io::Result<(String, PairedClient)> {
    let origin = credential.origin();
    PairedClient::new(origin, credential).map(|client| (origin.to_owned(), client))
}

/// Every saved pairing with its canonical origin. This reads the phone's
/// storage only: listing hosts makes no request to a host.
pub(crate) fn hosts() -> io::Result<Vec<PairedHost>> {
    crate::credentials::hosts()
}

/// Open one saved pairing by its local reference.
///
/// The client is built before the choice is recorded, so a saved credential
/// that cannot be opened leaves the previous active host in place. Only after
/// the client exists does the phone persist this pairing as its choice.
pub(crate) fn select(pairing: &str) -> io::Result<(String, PairedClient)> {
    let credential = crate::credentials::credential(pairing)?;
    let (origin, client) = paired_client(&credential)?;
    crate::credentials::activate(pairing)?;
    Ok((origin, client))
}

/// Explicitly discard pairing data this build cannot read. Only the Pair
/// screen calls this, after a decode failure.
pub(crate) fn reset() -> io::Result<bool> {
    crate::credentials::reset()
}

pub(crate) fn pair(address: String, code: String) -> io::Result<(String, String, PairedClient)> {
    let runtime = client::runtime()?;
    let credential = if code.trim().is_empty() && !address.contains("#pair=") {
        runtime.block_on(client::register_phone_window(&address, "OX Mobile"))?
    } else {
        let invitation = Invitation::parse(&address, &code)?;
        runtime.block_on(client::register_phone(invitation, "OX Mobile"))?
    };
    let (origin, client) = paired_client(&credential)?;
    let pairing = match crate::credentials::save(&credential) {
        Ok(pairing) => pairing,
        Err(error) => {
            let _ = runtime.block_on(client.revoke_self());
            let _ = credential.discard_key();
            return Err(error);
        }
    };
    Ok((pairing, origin, client))
}

/// Remove this phone's saved pairing for one host. Other saved hosts stay in
/// the envelope. Returns the pairing that is active afterwards, or `None` when
/// no host remains, and a warning when the host could not be told to revoke
/// this device.
pub(crate) fn remove(
    client: PairedClient,
    pairing: String,
) -> io::Result<(Option<String>, Option<String>)> {
    let revoked = client::runtime().and_then(|runtime| runtime.block_on(client.revoke_self()));
    let next = crate::credentials::remove(&pairing)?;
    Ok((
        next,
        revoked.err().map(|_| {
            "Pairing removed from this phone. Remove the device on the host to revoke it there."
                .into()
        }),
    ))
}

pub(crate) struct Directory {
    pub projects: Vec<PathBuf>,
    pub routes: Vec<Route>,
}

/// One page of the host's new-project picker, as `browse_folders` answers it.
#[derive(Debug, Deserialize)]
pub(crate) struct Folders {
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    pub folders: Vec<String>,
    pub more: bool,
}

/// Browse the host's folders through the same signed settings request the web
/// phone and desktop use. The host decides which folders a phone may see.
pub(crate) fn folders(
    client: PairedClient,
    path: Option<PathBuf>,
    after: Option<String>,
) -> io::Result<Folders> {
    let request = serde_json::json!({
        "action": "browse_folders",
        "path": path,
        "after": after,
    });
    let reply = client::runtime()?.block_on(client.settings(request))?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(crate) fn directory(client: PairedClient) -> io::Result<Directory> {
    let mut link = Link::open(&client)?;
    if !link.caps.iter().any(|cap| cap == "project_directory") {
        return Ok(link.directory);
    }
    write_frame(
        &mut link.socket,
        &Client::Discover {
            id: "projects".into(),
            projects: Some(ProjectQuery::List),
        },
    )?;
    loop {
        match read_frame(&mut link.input)? {
            Server::DiscoveredEnd {
                id,
                directory,
                errors,
            } if id == "projects" => {
                return match directory {
                    Some(directory) => Ok(Directory {
                        projects: directory
                            .checkouts
                            .into_iter()
                            .map(|entry| entry.path)
                            .collect(),
                        routes: directory.routes,
                    }),
                    None if errors.is_empty() => Ok(link.directory),
                    None => Err(io::Error::other(errors.join("\n"))),
                };
            }
            Server::Error { message, .. } => return Err(io::Error::other(message)),
            _ => {}
        }
    }
}

struct Link {
    socket: UnixStream,
    input: BufReader<UnixStream>,
    caps: Vec<String>,
    version: u32,
    directory: Directory,
}

impl Link {
    fn open(client: &PairedClient) -> io::Result<Self> {
        let runtime = client::runtime()?;
        let mut socket = runtime.block_on(client.session())?;
        socket.set_read_timeout(Some(Duration::from_secs(30)))?;
        socket.set_write_timeout(Some(Duration::from_secs(15)))?;
        let mut input = BufReader::new(socket.try_clone()?);
        write_frame(&mut socket, &Client::Hello { version: VERSION })?;
        match read_frame(&mut input)? {
            Server::Hello {
                version,
                capabilities,
                projects,
                routes,
                ..
            } if ox_desk_core::host_protocol::supported(version) => Ok(Self {
                socket,
                input,
                caps: capabilities,
                version,
                directory: Directory { projects, routes },
            }),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other(
                "This host uses an incompatible OX protocol.",
            )),
        }
    }
}

pub(crate) struct Session {
    pub store: Store,
    socket: UnixStream,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

pub(crate) fn subscribe(
    client: PairedClient,
    mut scope: Scope,
) -> io::Result<(Session, Receiver<LinkEvent>)> {
    scope.project =
        client::runtime()?.block_on(client.choose_project(&scope.project, &scope.route))?;
    let mut link = Link::open(&client)?;
    if !ox_desk_core::host_protocol::supports_route(link.version, &scope.route) {
        return Err(io::Error::other("Update the OX host to use this route."));
    }
    write_frame(
        &mut link.socket,
        &Client::Subscribe {
            scope: Some(scope.clone()),
            after: None,
            terminal: false,
        },
    )?;
    // Validate the first host frame with a timeout before starting the idle stream.
    let first = read_frame(&mut link.input)?;
    if let Server::Error { message, .. } = first {
        return Err(io::Error::other(message));
    }
    link.socket.set_read_timeout(None)?;
    let close = link.socket.try_clone()?;
    let (events, incoming) = flume::bounded::<LinkEvent>(256);
    events
        .send(LinkEvent::Host(Box::new(first)))
        .map_err(io::Error::other)?;
    let client_id = getrandom::u64().map_err(io::Error::other)?;
    let store = ReplicaTransport {
        request_prefix: format!("mobile-{client_id:016x}"),
        native_commands: true,
        worker_placement: link.caps.iter().any(|cap| cap == "worker_placement"),
    }
    .attach(scope, link.input, link.socket, move |event| {
        let _ = events.send(event);
    })?;
    Ok((
        Session {
            store,
            socket: close,
        },
        incoming,
    ))
}
