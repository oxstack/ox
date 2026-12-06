//! The remote API on the host's own key.
//!
//! Each QUIC stream a peer opens is one HTTP/1.1 connection into the host's
//! remote API routes. The listener opens no TCP or Unix socket.
use super::App;
use crate::iroh_link::{self, Stream};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use iroh::{
    Endpoint, SecretKey,
    endpoint::{Accepting, Connection},
    protocol::{AcceptError, IncomingFilterOutcome, ProtocolHandler, Router},
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, task::JoinHandle, task::JoinSet};

/// Who may be connected at once. The host key is public: anyone can find it
/// and connect, and a device must be able to before it has paired. So the
/// keys of paired devices have room of their own, and every other key shares
/// a small room it cannot stay in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Connections from the endpoint keys of paired devices and linked hosts.
    pub paired: usize,
    /// Connections from any other key. One more closes the oldest of them.
    pub unpaired: usize,
    /// Handshakes in progress. Further connections are refused until one ends.
    pub handshakes: usize,
    /// How long a key that has not paired may stay connected. Pairing by
    /// invitation is one request; a pairing window is polled for 50 seconds.
    pub unpaired_time: Duration,
    /// How often an unpaired connection is looked at again: it may have paired.
    pub recheck: Duration,
    /// Streams an unpaired connection may have open at once.
    pub unpaired_streams: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            paired: 64,
            unpaired: 16,
            handshakes: 64,
            unpaired_time: Duration::from_secs(120),
            recheck: Duration::from_secs(5),
            unpaired_streams: 8,
        }
    }
}
/// What a connection the host closes is told.
const BUSY: u32 = 1;
const UNPAIRED: u32 = 2;
/// iroh's own limit of streams open at once, given to a paired device.
const STREAMS: u32 = 100;

/// The endpoint key of the peer a request arrived from: the connection's
/// authenticated remote id. Set by the listener, never read from the request.
#[derive(Clone)]
pub(crate) struct PeerEndpoint(pub String);

pub(crate) struct Listener {
    router: Router,
    /// Keeps the chosen relay as home, with a fallback.
    home: Option<JoinHandle<()>>,
}
impl Listener {
    /// Stop accepting, end the work on every connection and close them.
    pub(crate) async fn stop(self) {
        if let Some(home) = self.home {
            home.abort();
            crate::relay::listener_stopped();
        }
        let _ = self.router.shutdown().await;
    }
    /// The local UDP sockets the endpoint is bound to, with an unspecified
    /// address replaced by loopback so a client on this machine can dial it.
    pub(crate) fn sockets(&self) -> Vec<std::net::SocketAddr> {
        self.router
            .endpoint()
            .bound_sockets()
            .into_iter()
            .map(|mut addr| {
                if addr.ip().is_unspecified() {
                    addr.set_ip(match addr {
                        std::net::SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                        std::net::SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
                    });
                }
                addr
            })
            .collect()
    }
    /// The home relay and whether the listener is connected to it. `None`
    /// when relays are off, as in tests.
    pub(crate) fn relay(&self) -> Option<crate::admin::RelayHealth> {
        use iroh::Watcher as _;
        let status = self.router.endpoint().home_relay_status().get();
        let relay = status.first()?;
        Some(crate::admin::RelayHealth {
            url: relay.url().to_string(),
            connected: relay.is_connected(),
            error: relay.last_error().map(|e| e.to_string()),
        })
    }
    #[cfg(test)]
    pub(crate) fn addr(&self) -> iroh::EndpointAddr {
        self.router.endpoint().addr()
    }
}

/// The remote API as an iroh protocol.
struct Remote {
    app: App,
    router: axum::Router,
    limits: Limits,
    paired: Arc<Semaphore>,
    /// Unpaired connections, oldest first.
    unpaired: Arc<Mutex<VecDeque<Connection>>>,
    handshakes: Arc<AtomicUsize>,
}
impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("limits", &self.limits)
            .finish()
    }
}

/// Counts one handshake until it is dropped.
struct Counted(Arc<AtomicUsize>);
impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count.clone())
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// An unpaired connection's place in the small room, given up when dropped.
struct Place {
    room: Arc<Mutex<VecDeque<Connection>>>,
    id: usize,
}
impl Drop for Place {
    fn drop(&mut self) {
        self.room
            .lock()
            .unwrap()
            .retain(|c| c.stable_id() != self.id);
    }
}

impl Remote {
    /// Whether this endpoint key is one a current paired device or linked
    /// host connected with.
    fn paired(&self, peer: &str) -> bool {
        self.app
            .state
            .lock()
            .unwrap()
            .relay_endpoint_ids()
            .iter()
            .any(|id| id == peer)
    }

    /// Take a place among the unpaired. When the room is full its oldest
    /// connection is closed: a device that is pairing needs seconds, so a
    /// peer that only holds places loses them to the next arrival.
    fn enter(&self, connection: &Connection) -> Place {
        let mut room = self.unpaired.lock().unwrap();
        room.push_back(connection.clone());
        while room.len() > self.limits.unpaired {
            if let Some(oldest) = room.pop_front() {
                oldest.close(BUSY.into(), b"busy");
            }
        }
        Place {
            room: self.unpaired.clone(),
            id: connection.stable_id(),
        }
    }

    /// Serve each stream the peer opens as one HTTP/1.1 connection. The
    /// streams end with this future.
    async fn serve(&self, connection: &Connection) {
        let router = self.router.clone().layer(axum::Extension(PeerEndpoint(
            connection.remote_id().to_string(),
        )));
        let mut streams = JoinSet::new();
        while let Ok((send, recv)) = connection.accept_bi().await {
            while streams.try_join_next().is_some() {}
            let service = TowerToHyperService::new(router.clone());
            streams.spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(10))
                    .serve_connection(TokioIo::new(Stream::new(send, recv)), service)
                    .with_upgrades()
                    .await;
            });
        }
    }
}

impl ProtocolHandler for Remote {
    async fn on_accepting(&self, accepting: Accepting) -> Result<Connection, AcceptError> {
        let _handshake = Counted::new(&self.handshakes);
        Ok(accepting.await?)
    }

    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // The peer may just have vouched for this host at the gate.
        crate::relay::peer_connected();
        let peer = connection.remote_id().to_string();
        let serve = self.serve(&connection);
        if self.paired(&peer) {
            let Ok(_permit) = self.paired.clone().try_acquire_owned() else {
                connection.close(BUSY.into(), b"busy");
                return Ok(());
            };
            connection.set_max_concurrent_bi_streams(STREAMS.into());
            serve.await;
            return Ok(());
        }
        let place = self.enter(&connection);
        let since = Instant::now();
        tokio::pin!(serve);
        loop {
            tokio::select! {
                _ = &mut serve => return Ok(()),
                _ = tokio::time::sleep(self.limits.recheck) => {}
            }
            // It paired on this connection: it moves to the paired, and
            // nothing it has open is interrupted.
            if self.paired(&peer)
                && let Ok(_permit) = self.paired.clone().try_acquire_owned()
            {
                drop(place);
                connection.set_max_concurrent_bi_streams(STREAMS.into());
                serve.await;
                return Ok(());
            }
            if since.elapsed() >= self.limits.unpaired_time {
                connection.close(UNPAIRED.into(), b"unpaired");
                return Ok(());
            }
        }
    }
}

/// Start answering on the host key. Returns the host's key address.
pub(crate) async fn start(app: App) -> io::Result<(String, Listener)> {
    start_with(app, Limits::default()).await
}

pub(crate) async fn start_with(app: App, limits: Limits) -> io::Result<(String, Listener)> {
    let (key, dir) = {
        let state = app.state.lock().unwrap();
        (
            SecretKey::from_bytes(&state.iroh_key()?),
            state.dir().to_owned(),
        )
    };
    let origin = iroh_link::origin_of(key.public());
    // Tests stay on the machine whatever the setting.
    // An unreadable setting must not take remote access down with it.
    let setting = if iroh_link::stays_local() {
        None
    } else {
        Some(crate::relay::Setting::load(&dir).unwrap_or_else(|e| {
            eprintln!("ox-host: ignoring the relay setting: {e}");
            crate::relay::Setting::Public
        }))
    };
    // Every connection starts with the streams an unpaired key may have: a
    // limit lowered after the handshake does not take back what was granted.
    // The API uses no one-way streams.
    let transport = iroh::endpoint::QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(limits.unpaired_streams.into())
        .max_concurrent_uni_streams(0u32.into())
        .build();
    let mut builder = iroh_link::builder()
        .secret_key(key)
        .transport_config(transport);
    let start = setting.as_ref().and_then(crate::relay::home);
    if let Some(setting) = &setting {
        builder = builder.relay_mode(crate::relay::relay_mode(start.as_ref()));
        if let Some(data) = setting.user_data() {
            builder = builder.user_data_for_address_lookup(data);
        }
    }
    let endpoint: Endpoint = builder.bind().await.map_err(io::Error::other)?;
    let home = setting
        .is_some()
        .then(|| tokio::spawn(crate::relay::manage(endpoint.clone(), dir, start)));
    let handshakes = Arc::new(AtomicUsize::new(0));
    let remote = Remote {
        router: super::iroh_router(app.clone()),
        app,
        limits,
        paired: Arc::new(Semaphore::new(limits.paired)),
        unpaired: Arc::default(),
        handshakes: handshakes.clone(),
    };
    let router = Router::builder(endpoint)
        // Refused before any handshake work is done for it.
        .incoming_filter(Arc::new(move |_| {
            if handshakes.load(Ordering::Relaxed) >= limits.handshakes {
                IncomingFilterOutcome::Reject
            } else {
                IncomingFilterOutcome::Accept
            }
        }))
        .accept(iroh_link::ALPN, remote)
        .spawn();
    Ok((origin, Listener { router, home }))
}
