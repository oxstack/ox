//! A test binary must explicitly enable this transport before a disposable
//! host on this machine can be dialed by its local address. Release binaries
//! always find a host through iroh's relay and address lookup.
//!
//! `OX_TEST_IROH_ADDR=<host key>@<ip:port>[,<ip:port>…]` names where the
//! fixture host's key listener is bound; the host reports it in the
//! administration reply's `iroh_sockets`. Several hosts are separated by `;`.
use std::{
    env,
    str::FromStr,
    sync::atomic::{AtomicBool, Ordering},
};
static ENABLED: AtomicBool = AtomicBool::new(cfg!(test));
#[cfg(feature = "fixture-transport")]
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}
pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed) && env::var_os("OX_TEST_IROH_ADDR").is_some()
}
/// Make the fixture host named by `OX_TEST_IROH_ADDR` reachable when
/// `origin` is its key.
pub(super) fn register(origin: &str) {
    if !enabled() {
        return;
    }
    let value = env::var("OX_TEST_IROH_ADDR").unwrap();
    for entry in value.split(';').filter(|e| !e.trim().is_empty()) {
        let (key, sockets) = entry
            .trim()
            .split_once('@')
            .expect("OX_TEST_IROH_ADDR is <host key>@<ip:port>[,<ip:port>…][;…]");
        if crate::pairing::iroh_origin(&format!("{}{key}", crate::pairing::IROH_SCHEME)).as_deref()
            != Some(origin)
        {
            continue;
        }
        let id = iroh::EndpointId::from_str(key).expect("fixture host key");
        let mut addr = iroh::EndpointAddr::new(id);
        for socket in sockets.split(',') {
            let socket: std::net::SocketAddr = socket.parse().expect("fixture host socket");
            assert!(
                socket.ip().is_loopback(),
                "fixture hosts listen on loopback"
            );
            addr = addr.with_ip_addr(socket);
        }
        crate::iroh_link::know(addr);
    }
}
