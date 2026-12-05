//! Direct connections to an OX host by its public key.
//!
//! An iroh origin is `iroh://<host key>`. The key is the host's whole address:
//! the connection is encrypted to it end to end, so nobody on the path, a
//! relay included, can read the traffic or answer in the host's place. Each
//! request or socket is one QUIC stream carrying the same HTTP the Serve
//! origin carries, so the host's routes, device credentials and signed
//! requests are unchanged.
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    str::FromStr,
    sync::Mutex,
    task::{Context, Poll},
    time::Duration,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One protocol version per incompatible change to what a stream carries.
pub(crate) const ALPN: &[u8] = b"ox/host/1";
/// The identity every request over iroh carries towards the host's device
/// registry. Every device paired today is recorded under it; a device
/// recorded under any other login paired through Tailscale and is dropped.
pub const LOGIN: &str = "ox-iroh";
const REPLY_LIMIT: usize = 64 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(12);

pub use crate::pairing::{IROH_SCHEME as SCHEME, iroh_origin as origin};

pub fn is_origin(input: &str) -> bool {
    input.starts_with(SCHEME)
}

#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) fn origin_of(id: EndpointId) -> String {
    format!("{SCHEME}{id}")
}

fn id(origin: &str) -> io::Result<EndpointId> {
    self::origin(origin)
        .and_then(|o| EndpointId::from_str(&o[SCHEME.len()..]).ok())
        .ok_or_else(|| io::Error::other("Invalid OX host key"))
}

/// A host's short name for people: the first eight characters of its key.
pub fn short_name(origin: &str) -> Option<&str> {
    origin.strip_prefix(SCHEME).and_then(|key| key.get(..8))
}

/// Where a host can be reached without asking the address lookup service.
/// Tests register it so that nothing leaves the machine.
#[cfg(any(test, feature = "fixture-transport"))]
static KNOWN: Mutex<Option<HashMap<EndpointId, EndpointAddr>>> = Mutex::new(None);

#[cfg(any(test, feature = "fixture-transport"))]
pub fn know(addr: EndpointAddr) {
    KNOWN
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(addr.id, addr);
}

fn address(id: EndpointId) -> EndpointAddr {
    #[cfg(any(test, feature = "fixture-transport"))]
    if let Some(addr) = KNOWN.lock().unwrap().as_ref().and_then(|m| m.get(&id)) {
        return addr.clone();
    }
    EndpointAddr::from(id)
}

/// The builder every OX endpoint starts from. Tests stay on the machine: no
/// relay and no address lookup.
pub(crate) fn builder() -> iroh::endpoint::Builder {
    if cfg!(any(test, feature = "fixture-transport"))
        && std::env::var_os("OX_IROH_PUBLIC").is_none()
    {
        Endpoint::builder(presets::Minimal).relay_mode(iroh::RelayMode::Disabled)
    } else {
        Endpoint::builder(presets::N0)
    }
}

/// Run on the client runtime, which outlives every caller. The endpoint and
/// its connections are driven there, so a caller on a shorter-lived runtime
/// cannot take them down with it.
async fn on_runtime<T: Send + 'static>(
    work: impl Future<Output = io::Result<T>> + Send + 'static,
) -> io::Result<T> {
    crate::client::runtime()?
        .spawn(work)
        .await
        .map_err(io::Error::other)?
}

/// This process's own endpoint. Its key is new on every start: a device is
/// known to a host by its pairing credential and signing key, not by this key.
async fn endpoint() -> io::Result<&'static Endpoint> {
    static ENDPOINT: tokio::sync::OnceCell<Endpoint> = tokio::sync::OnceCell::const_new();
    ENDPOINT
        .get_or_try_init(|| on_runtime(async { builder().bind().await.map_err(io::Error::other) }))
        .await
}

static LIVE: Mutex<Option<HashMap<EndpointId, Connection>>> = Mutex::new(None);

fn unreachable(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        format!("Could not reach the OX host: {error}"),
    )
}

async fn connect(id: EndpointId) -> io::Result<Connection> {
    let endpoint = endpoint().await?;
    let connection = on_runtime(async move {
        tokio::time::timeout(CONNECT, endpoint.connect(address(id), ALPN))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "The OX host did not answer."))?
            .map_err(unreachable)
    })
    .await?;
    LIVE.lock()
        .unwrap()
        .get_or_insert_default()
        .insert(id, connection.clone());
    Ok(connection)
}

/// Stop reusing the connection to this host. A request that failed or timed
/// out may have been on a path that died with a network change, which the
/// connection itself only notices later; the next request dials again.
pub(crate) fn forget(origin: &str) {
    if let (Ok(id), Some(live)) = (id(origin), LIVE.lock().unwrap().as_mut()) {
        live.remove(&id);
    }
}

/// Open one stream to the host, reusing the live connection when there is one.
pub(crate) async fn open(origin: &str) -> io::Result<Stream> {
    let id = id(origin)?;
    let live = LIVE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(&id).cloned())
        .filter(|c| c.close_reason().is_none());
    if let Some(connection) = live
        && let Ok((send, recv)) = connection.open_bi().await
    {
        return Ok(Stream { send, recv });
    }
    let connection = connect(id).await?;
    let (send, recv) = connection.open_bi().await.map_err(unreachable)?;
    Ok(Stream { send, recv })
}

/// Both directions of one QUIC stream as a single byte stream.
pub(crate) struct Stream {
    send: SendStream,
    recv: RecvStream,
}
impl Stream {
    #[cfg_attr(not(feature = "server"), allow(dead_code))]
    pub(crate) fn new(send: SendStream, recv: RecvStream) -> Self {
        Self { send, recv }
    }
}
impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

pub(crate) struct Answer {
    pub status: hyper::StatusCode,
    pub headers: hyper::HeaderMap,
    pub body: Bytes,
}

/// One `POST /api/{path}` with a JSON body over a stream of its own.
pub(crate) async fn post(
    origin: &str,
    path: &str,
    cookie: Option<&hyper::header::HeaderValue>,
    body: Vec<u8>,
    timeout: Duration,
    identity: Option<&crate::devices::ClientIdentity>,
) -> io::Result<Answer> {
    let exchange = async {
        let stream = open(origin).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .map_err(unreachable)?;
        let driver = tokio::spawn(connection);
        let mut request = hyper::Request::post(format!("/api/{path}"))
            .header(hyper::header::HOST, &origin[SCHEME.len()..])
            .header(hyper::header::ORIGIN, origin)
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .header(hyper::header::CONNECTION, "close");
        if let Some(cookie) = cookie {
            request = request.header(hyper::header::COOKIE, cookie);
        }
        if let Some(identity) = identity {
            if let Some(platform) = &identity.platform {
                request = request.header(crate::devices::PLATFORM_HEADER, platform.as_str());
            }
            if let Some(version) = &identity.app_version {
                request = request.header(crate::devices::VERSION_HEADER, version.as_str());
            }
        }
        let request = request
            .body(Full::new(Bytes::from(body)))
            .map_err(io::Error::other)?;
        let response = sender.send_request(request).await.map_err(unreachable)?;
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, REPLY_LIMIT)
            .collect()
            .await
            .map_err(|_| io::Error::other("The OX host sent an unreadable reply."))?
            .to_bytes();
        driver.abort();
        Ok(Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    };
    let answer = tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "The OX host did not answer."))
        .and_then(|answer| answer);
    if answer.is_err() {
        forget(origin);
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_canonical_host_key_is_an_origin() {
        let key = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let canonical = origin_of(key);
        assert_eq!(origin(&canonical).as_deref(), Some(canonical.as_str()));
        assert_eq!(
            origin(&format!("{canonical}/")).as_deref(),
            Some(canonical.as_str())
        );
        assert_eq!(short_name(&canonical).map(str::len), Some(8));
        for refused in [
            canonical.to_uppercase(),
            format!("{canonical}/path"),
            format!("{canonical}#pair=x"),
            canonical.replace("iroh://", "https://"),
            canonical[..canonical.len() - 1].to_owned(),
            "iroh://".to_owned(),
        ] {
            assert!(origin(&refused).is_none(), "{refused}");
        }
    }
}
