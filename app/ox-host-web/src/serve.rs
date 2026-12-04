//! What `tailscale serve status --json` says about OX's HTTPS port. Shared by
//! the desktop's Remote access setup and `ox host doctor`, so both judge
//! Funnel and conflicting mappings the same way.
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Config {
    /// Nothing serves the port.
    Free,
    /// The port serves exactly the expected origin, proxied to OX's loopback listener.
    Owned,
    /// Something else uses the port.
    Conflict,
    /// Funnel publishes the port to the internet.
    Public,
}

/// Use the same private socket directory selection as the administration endpoint.
pub fn socket_path(dir: &std::path::Path, port: u16) -> std::path::PathBuf {
    crate::admin::named_socket_path(dir, &format!("serve-{port}.sock"))
}

pub fn proxy_target(dir: &std::path::Path, port: u16) -> String {
    format!("unix:{}", socket_path(dir, port).display())
}

/// HTTPS ports above 1024 are valid for OX Serve mappings.
pub fn valid_https_port(port: u16) -> bool {
    port >= 1024
}

/// Extract the HTTPS Serve port from a canonical origin (`https://host.ts.net:8443`).
pub fn https_port(origin: &str) -> Option<u16> {
    let u = url::Url::parse(origin).ok()?;
    u.port().filter(|p| valid_https_port(*p))
}

/// `https` is the Serve HTTPS port ("8443"), `proxy` the loopback URL OX
/// expects (`http://127.0.0.1:48162`).
pub fn configuration(v: &Value, authority: &str, https: &str, proxy: &str) -> Config {
    let port_match = |name: &str| name.rsplit_once(':').is_some_and(|(_, p)| p == https);
    if v["AllowFunnel"]
        .as_object()
        .is_some_and(|m| m.iter().any(|(k, b)| port_match(k) && b == true))
    {
        return Config::Public;
    }
    if let Some(fg) = v["Foreground"].as_object() {
        for f in fg.values() {
            match configuration(f, authority, https, proxy) {
                Config::Public => return Config::Public,
                Config::Free => (),
                _ => return Config::Conflict,
            }
        }
    }
    let tcp = &v["TCP"][https];
    let mut webs = v["Web"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| port_match(k));
    match (webs.next(), webs.next()) {
        (None, None) if tcp.is_null() => Config::Free,
        (Some((key, web)), None)
            if key == authority
                && tcp["HTTPS"] == true
                && web["Handlers"].as_object().is_some_and(|m| m.len() == 1)
                && web["Handlers"]["/"]["Proxy"] == proxy =>
        {
            Config::Owned
        }
        _ => Config::Conflict,
    }
}

pub use crate::pairing::origin;

pub fn session_url(input: &str, thread: &str) -> Option<String> {
    let mut url = url::Url::parse(&crate::pairing::host_origin(input)?).ok()?;
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("thread", thread)
        .finish();
    url.set_fragment(Some(&fragment));
    Some(url.into())
}
