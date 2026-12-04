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

pub(crate) struct Listener {
    endpoint: Endpoint,
    task: JoinHandle<()>,
}
impl Listener {
    pub(crate) async fn stop(self) {
        self.task.abort();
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
    let key = SecretKey::from_bytes(&app.state.lock().unwrap().iroh_key()?);
    let origin = iroh_link::origin_of(key.public());
    let endpoint = iroh_link::builder()
        .secret_key(key)
        .alpns(vec![iroh_link::ALPN.to_vec()])
        .bind()
        .await
        .map_err(io::Error::other)?;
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
    Ok((origin, Listener { endpoint, task }))
}
