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
    let origin = crate::pairing::iroh_origin(origin);
    let value = env::var("OX_TEST_IROH_ADDR").unwrap();
    for entry in value.split(';').filter(|e| !e.trim().is_empty()) {
        let (key, sockets) = entry
            .trim()
            .split_once('@')
            .expect("OX_TEST_IROH_ADDR is <host key>@<ip:port>[,<ip:port>…][;…]");
        if crate::pairing::iroh_origin(&format!("{}{key}", crate::pairing::IROH_SCHEME)) != origin {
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

/// Register the runner's key listener for a simulator build. Android's
/// emulator routes 10.0.2.2 to the runner's loopback interface.
#[cfg(feature = "fixture-transport")]
pub fn know_simulator_host(origin: &str, port: u16) -> std::io::Result<()> {
    let key = crate::pairing::iroh_origin(origin)
        .and_then(|origin| origin[crate::pairing::IROH_SCHEME.len()..].parse().ok())
        .ok_or_else(|| std::io::Error::other("Invalid fixture host key"))?;
    let ip = if cfg!(target_os = "android") {
        std::net::Ipv4Addr::new(10, 0, 2, 2)
    } else {
        std::net::Ipv4Addr::LOCALHOST
    };
    crate::iroh_link::know(iroh::EndpointAddr::new(key).with_ip_addr((ip, port).into()));
    Ok(())
}
