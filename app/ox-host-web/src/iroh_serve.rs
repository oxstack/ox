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
use iroh::{Endpoint, SecretKey};
use std::{io, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, task::JoinHandle};

/// Peers connected at once. A paired device holds one connection.
const CONNECTIONS: usize = 64;

/// The endpoint key of the peer a request arrived from: the connection's
/// authenticated remote id. Set by the listener, never read from the request.
#[derive(Clone)]
pub(crate) struct PeerEndpoint(pub String);

pub(crate) struct Listener {
    endpoint: Endpoint,
    task: JoinHandle<()>,
    /// Keeps the chosen relay as home, with a fallback.
    home: Option<JoinHandle<()>>,
}
impl Listener {
    pub(crate) async fn stop(self) {
        self.task.abort();
        if let Some(home) = self.home {
            home.abort();
            crate::relay::listener_stopped();
        }
        self.endpoint.close().await;
    }
    /// The local UDP sockets the endpoint is bound to, with an unspecified
    /// address replaced by loopback so a client on this machine can dial it.
    pub(crate) fn sockets(&self) -> Vec<std::net::SocketAddr> {
        self.endpoint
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
        let status = self.endpoint.home_relay_status().get();
        let relay = status.first()?;
        Some(crate::admin::RelayHealth {
            url: relay.url().to_string(),
            connected: relay.is_connected(),
            error: relay.last_error().map(|e| e.to_string()),
        })
    }
    #[cfg(test)]
    pub(crate) fn addr(&self) -> iroh::EndpointAddr {
        self.endpoint.addr()
    }
}

/// Start answering on the host key. Returns the host's key address.
pub(crate) async fn start(app: App) -> io::Result<(String, Listener)> {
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
    let mut builder = iroh_link::builder()
        .secret_key(key)
        .alpns(vec![iroh_link::ALPN.to_vec()]);
    let start = setting.as_ref().and_then(crate::relay::home);
    if let Some(setting) = &setting {
        builder = builder.relay_mode(crate::relay::relay_mode(start.as_ref()));
        if let Some(data) = setting.user_data() {
            builder = builder.user_data_for_address_lookup(data);
        }
    }
    let endpoint = builder.bind().await.map_err(io::Error::other)?;
    let home = setting
        .is_some()
        .then(|| tokio::spawn(crate::relay::manage(endpoint.clone(), dir, start)));
    let router = super::iroh_router(app);
    let accepting = endpoint.clone();
    let task = tokio::spawn(async move {
        let connections = Arc::new(Semaphore::new(CONNECTIONS));
        while let Some(incoming) = accepting.accept().await {
            let Ok(permit) = connections.clone().try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let router = router.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(connection) = incoming.await else {
                    return;
                };
                // The peer may just have vouched for this host at the gate.
                crate::relay::peer_connected();
                let router = router.layer(axum::Extension(PeerEndpoint(
                    connection.remote_id().to_string(),
                )));
                while let Ok((send, recv)) = connection.accept_bi().await {
                    let service = TowerToHyperService::new(router.clone());
                    tokio::spawn(async move {
                        let _ = hyper::server::conn::http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(10))
                            .serve_connection(TokioIo::new(Stream::new(send, recv)), service)
                            .with_upgrades()
                            .await;
                    });
                }
            });
        }
    });
    Ok((
        origin,
        Listener {
            endpoint,
            task,
            home,
        },
    ))
}
