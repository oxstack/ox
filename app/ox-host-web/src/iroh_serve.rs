//! The remote API on the host's own key.
//!
//! Each QUIC stream a peer opens is one HTTP/1.1 connection into the same
//! routes Tailscale Serve reaches, so a request means the same thing on
//! either door. The listener opens no TCP or Unix socket.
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
