use crate::host_status::ConnectionOverview;
use flume::Receiver;
use ox_desk_core::{
    host_protocol::{
        Client, HostInfo, ProcessView, ProjectQuery, Scope, Server, VERSION, read_frame,
        write_frame,
    },
    links::LinkEvent,
    live_catalog::{LiveCatalogEvent, decode_delta, decode_snapshot},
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
    thread,
    time::Duration,
};

pub(crate) fn cached_client() -> io::Result<Option<(String, PairedClient)>> {
    let credential = crate::credentials::load()?;
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    eprintln!("OX Mobile Keychain lookup succeeded");
    credential.as_ref().map(paired_client).transpose()
}

fn paired_client(credential: &Credential) -> io::Result<(String, PairedClient)> {
    let origin = credential.origin();
    PairedClient::new(origin, credential).map(|client| (origin.to_owned(), client))
}

pub(crate) fn pair(address: String, code: String) -> io::Result<(String, PairedClient)> {
    let runtime = client::runtime()?;
    let credential = if code.trim().is_empty() && !address.contains("#pair=") {
        runtime.block_on(client::register_phone_window(&address, "OX Mobile"))?
    } else {
        let invitation = Invitation::parse(&address, &code)?;
        runtime.block_on(client::register_phone(invitation, "OX Mobile"))?
    };
    let (origin, client) = paired_client(&credential)?;
    if let Err(error) = crate::credentials::save(&credential) {
        let _ = runtime.block_on(client.revoke_self());
        let _ = credential.discard_key();
        return Err(error);
    }
    Ok((origin, client))
}

pub(crate) fn remove(client: PairedClient) -> io::Result<Option<String>> {
    let revoked = client::runtime().and_then(|runtime| runtime.block_on(client.revoke_self()));
    crate::credentials::clear()?;
    Ok(revoked.err().map(|_| {
        "Pairing removed from this phone. Remove the device on the host to revoke it there.".into()
    }))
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
    /// The host's own name and version from its hello. Kept only for the
    /// connection screen's fallback when the host predates `WatchHost`.
    hello_name: Option<String>,
    hello_version: Option<String>,
}

/// The request id for the one process listing this phone asks for. The host
/// echoes it, so a frame answering another request is not taken as this answer.
const PROCESSES_REQUEST: &str = "mobile-processes";

/// The host's live processes, read only. The answer is the same `ProcessView`
/// list the desktop sidebar and the web running page draw. A host that predates
/// the `processes` capability never answers `ListProcesses`, so say so instead
/// of waiting out the read timeout.
pub(crate) fn processes(client: PairedClient) -> io::Result<Vec<ProcessView>> {
    let mut link = Link::open(&client)?;
    if !link.caps.iter().any(|cap| cap == "processes") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This host does not offer a process list. Update OX on the host, then try again.",
        ));
    }
    write_frame(
        &mut link.socket,
        &Client::ListProcesses {
            id: PROCESSES_REQUEST.into(),
        },
    )?;
    loop {
        match read_frame(&mut link.input)? {
            Server::Processes { id, processes } if id == PROCESSES_REQUEST => return Ok(processes),
            Server::Error { id, message }
                if id.as_deref().is_none_or(|id| id == PROCESSES_REQUEST) =>
            {
                return Err(io::Error::other(message));
            }
            _ => {}
        }
    }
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
                host,
            } if ox_desk_core::host_protocol::supported(version) => {
                let (hello_name, hello_version) = match host {
                    Some(host) => (host.name, Some(host.version)),
                    None => (None, None),
                };
                Ok(Self {
                    socket,
                    input,
                    caps: capabilities,
                    version,
                    directory: Directory { projects, routes },
                    hello_name,
                    hello_version,
                })
            }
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

pub(crate) enum CatalogEvent {
    Live(Box<LiveCatalogEvent>),
    Disconnected(String),
}

/// A closed UI channel is how the screen asks the reader thread to stop.
fn send_catalog(sender: &flume::Sender<CatalogEvent>, event: LiveCatalogEvent) -> io::Result<()> {
    sender
        .send(CatalogEvent::Live(Box::new(event)))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
}

/// A read-only link that follows the host's live multi-project catalog.
///
/// Dropping it shuts the socket down, which wakes the reader thread even while
/// it waits on an idle stream. The reader also stops as soon as its bounded
/// channel has no receiver.
pub(crate) struct CatalogWatch {
    socket: UnixStream,
    events: Receiver<CatalogEvent>,
}

impl CatalogWatch {
    pub(crate) fn events(&self) -> Receiver<CatalogEvent> {
        self.events.clone()
    }
}

impl Drop for CatalogWatch {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Follow `Client::WatchCatalog` on its own authenticated link.
///
/// The host answers with a snapshot once. That frame is read under the
/// handshake's timeout; only a successful snapshot clears it for the idle
/// stream. There is no polling and no reconnection here: the caller decides
/// when to retry.
pub(crate) fn watch_catalog(client: PairedClient) -> io::Result<CatalogWatch> {
    let mut link = Link::open(&client)?;
    if !link.caps.iter().any(|cap| cap == "live_catalog") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Update OX on the host to list sessions across projects.",
        ));
    }
    write_frame(&mut link.socket, &Client::WatchCatalog)?;
    let first = read_frame(&mut link.input)?;
    let scopes = match first {
        Server::Snapshot { scopes, .. } => scopes,
        Server::Error { message, .. } => return Err(io::Error::other(message)),
        _ => {
            return Err(io::Error::other(
                "This host did not send the live session list.",
            ));
        }
    };
    // The watch answers only the snapshot above, then stays idle.
    link.socket.set_read_timeout(None)?;
    let (sender, events) = flume::bounded::<CatalogEvent>(256);
    let mut input = link.input;
    thread::Builder::new()
        .name("ox-mobile-catalog".into())
        .spawn(move || {
            // The UI consumes this channel as soon as `watch_catalog` returns,
            // so the snapshot can be decoded here without blocking the caller.
            if decode_snapshot(scopes, |event| send_catalog(&sender, event)).is_err() {
                return;
            }
            loop {
                let result = match read_frame(&mut input) {
                    Ok(Server::Snapshot { scopes, .. }) => {
                        decode_snapshot(scopes, |event| send_catalog(&sender, event))
                    }
                    Ok(Server::Delta {
                        scope,
                        changes,
                        cursor,
                    }) => {
                        decode_delta(scope, cursor, changes, |event| send_catalog(&sender, event))
                    }
                    Ok(Server::Error { message, .. }) => {
                        let _ = sender.send(CatalogEvent::Disconnected(message));
                        break;
                    }
                    Ok(_) => Ok(()),
                    Err(error) => {
                        let _ = sender.send(CatalogEvent::Disconnected(error.to_string()));
                        break;
                    }
                };
                if result.is_err() {
                    break;
                }
            }
        })
        .map_err(io::Error::other)?;
    Ok(CatalogWatch {
        socket: link.socket,
        events,
    })
}

pub(crate) enum ConnectionEvent {
    /// The host's next status sample, already reduced to safe fields.
    Status(ConnectionOverview),
    /// The watch ended. Only the error kind crosses, never the host's text.
    Disconnected(io::ErrorKind),
}

/// A read-only link that follows the host's own status samples.
///
/// Dropping it shuts the socket down, which wakes the reader thread even while
/// it waits for the next sample. The reader also stops as soon as its bounded
/// channel has no receiver.
pub(crate) struct HostWatch {
    socket: UnixStream,
    events: Receiver<ConnectionEvent>,
}

impl HostWatch {
    pub(crate) fn events(&self) -> Receiver<ConnectionEvent> {
        self.events.clone()
    }
}

impl Drop for HostWatch {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Open the paired host's connection status.
///
/// A host that advertises `host_status` answers `Client::WatchHost` with its
/// current sample and then one every resource interval. A host that predates
/// the capability is still reachable: the hello's own name and version become
/// a one-shot overview, and no watch is started.
pub(crate) fn watch_host(
    client: PairedClient,
) -> io::Result<(ConnectionOverview, Option<HostWatch>)> {
    let mut link = Link::open(&client)?;
    let protocol = link.version;
    if !link.caps.iter().any(|cap| cap == "host_status") {
        let overview = ConnectionOverview::new(
            link.hello_name.as_deref(),
            link.hello_version.as_deref(),
            protocol,
            None,
            false,
        );
        return Ok((overview, None));
    }
    write_frame(&mut link.socket, &Client::WatchHost)?;
    let first = match read_frame(&mut link.input)? {
        Server::HostStatus { host } => host,
        Server::Error { message, .. } => return Err(io::Error::other(message)),
        _ => {
            return Err(io::Error::other(
                "This host did not send its connection status.",
            ));
        }
    };
    let fallback = link.hello_name.clone();
    let overview = reduce_overview(&first, protocol, fallback.as_deref());
    // The watch answers only the sample above, then stays idle between samples.
    link.socket.set_read_timeout(None)?;
    let (sender, events) = flume::bounded::<ConnectionEvent>(8);
    let mut input = link.input;
    thread::Builder::new()
        .name("ox-mobile-host".into())
        .spawn(move || {
            loop {
                match read_frame(&mut input) {
                    Ok(Server::HostStatus { host }) => {
                        if sender
                            .send(ConnectionEvent::Status(reduce_overview(
                                &host,
                                protocol,
                                fallback.as_deref(),
                            )))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(Server::Error { .. }) => {
                        let _ = sender.send(ConnectionEvent::Disconnected(io::ErrorKind::Other));
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = sender.send(ConnectionEvent::Disconnected(error.kind()));
                        break;
                    }
                }
            }
        })
        .map_err(io::Error::other)?;
    Ok((
        overview,
        Some(HostWatch {
            socket: link.socket,
            events,
        }),
    ))
}

/// Reduce the host's status to the fields the screen may show. Everything
/// else in `HostInfo` (resources, usage, labels, ids) stays here.
fn reduce_overview(
    host: &HostInfo,
    protocol: u32,
    fallback_name: Option<&str>,
) -> ConnectionOverview {
    ConnectionOverview::new(
        host.name.as_deref().or(fallback_name),
        Some(host.version.as_str()),
        protocol,
        host.resources
            .as_ref()
            .map(|resources| resources.running_workers),
        true,
    )
}
