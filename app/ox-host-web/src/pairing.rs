//! Host addresses, pairing codes and what an invitation grants.

#[cfg(feature = "client")]
use std::io;

use serde::{Deserialize, Serialize};

/// Shown wherever a pairing made through Tailscale is met: OX now reaches a
/// host only by its key, so such a pairing has to be made again.
pub const LEGACY_TAILSCALE_HELP: &str = "This pairing used Tailscale, which OX no longer uses. Pair again: run `ox host pair` on the host and scan or paste the invitation.";

/// What one invitation lets its holder become on the host. The host operator
/// chooses it when making the invitation; the redeeming side only names the
/// role it asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grants {
    /// A paired phone or desktop that operates this host.
    pub device: bool,
    /// Terminal access for that device. Only meaningful with `device`.
    pub terminal: bool,
    /// A worker host link: another OX host may launch workers here.
    pub worker: bool,
}
impl Default for Grants {
    fn default() -> Self {
        Self::DEVICE
    }
}
impl Grants {
    pub const DEVICE: Self = Self {
        device: true,
        terminal: false,
        worker: false,
    };
    pub const NONE: Self = Self {
        device: false,
        terminal: false,
        worker: false,
    };
    /// A device invitation, with or without terminal access: what the
    /// previous release's administration socket expresses without `grants`.
    pub fn legacy_device(&self) -> bool {
        self.device && !self.worker
    }
    /// Whether this grants `role`.
    pub fn allows(self, role: Role) -> bool {
        match role {
            Role::Device => self.device,
            Role::Worker => self.worker,
        }
    }
    /// The same grants with `role` added.
    pub fn with(mut self, role: Role) -> Self {
        match role {
            Role::Device => self.device = true,
            Role::Worker => self.worker = true,
        }
        self
    }
    /// At least one role, and terminal access only for a device.
    pub fn valid(self) -> bool {
        (self.device || self.worker) && (!self.terminal || self.device)
    }
}

/// The role one redemption of an invitation asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A phone or desktop that operates the host.
    Device,
    /// Another OX host that launches workers on this one.
    Worker,
}

pub const IROH_SCHEME: &str = "iroh://";

/// Accepts and normalizes exactly `iroh://<64 lowercase hex characters>`: a
/// host addressed by its public key.
pub fn iroh_origin(input: &str) -> Option<String> {
    let key = input.trim_end_matches('/').strip_prefix(IROH_SCHEME)?;
    (key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| format!("{IROH_SCHEME}{key}"))
}

/// Whether a saved host address is a pairing made through Tailscale, which
/// OX no longer uses: every such pairing has an `https://` origin. Lists show
/// [`LEGACY_TAILSCALE_HELP`] and a way to remove it instead of opening it.
pub fn is_legacy_tailscale(origin: &str) -> bool {
    origin.starts_with("https://")
}

/// A host address short enough for a secondary line under the host's name:
/// the scheme and the first eight characters of the key. Anything else is
/// returned unchanged.
pub fn short_address(origin: &str) -> String {
    match iroh_origin(origin) {
        Some(origin) => format!("{}…", &origin[..IROH_SCHEME.len() + 8]),
        None => origin.to_owned(),
    }
}

/// Every address a paired client may hold for a host: its key.
pub fn host_origin(input: &str) -> Option<String> {
    iroh_origin(input)
}

pub fn manual_code(input: &str) -> Option<String> {
    let text: String = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'-')
        .map(|b| match b.to_ascii_uppercase() {
            b'O' => '0',
            b'I' | b'L' => '1',
            b => char::from(b),
        })
        .collect();
    (text.len() == 12 && text.bytes().all(|b| b.is_ascii_alphanumeric() && b != b'U'))
        .then_some(text)
}

/// Normalize a printed invitation token or a typed 12-character code.
///
/// A full invitation token is already canonical unpadded base64url. Anything
/// else goes through the same manual-code normalization the host prints.
#[cfg(feature = "client")]
pub(crate) fn normalize_code(input: &str) -> io::Result<String> {
    if input.len() == 43
        && input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(input.to_owned())
    } else {
        manual_code(input).ok_or_else(|| {
            io::Error::other("Enter the 12-character code or paste the full invitation link.")
        })
    }
}

/// The address to ask for a pairing window: a host's key.
#[cfg(feature = "client")]
pub(crate) fn window_origin(address: &str) -> io::Result<String> {
    iroh_origin(address.trim().trim_end_matches('/'))
        .ok_or_else(|| io::Error::other("Enter the iroh:// address printed by ox host pair."))
}

/// A link that opens one conversation on a host the device is paired with.
pub fn session_url(input: &str, thread: &str) -> Option<String> {
    let mut url = url::Url::parse(&host_origin(input)?).ok()?;
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("thread", thread)
        .finish();
    url.set_fragment(Some(&fragment));
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_address_is_shortened_to_its_first_key_characters() {
        let origin = format!("iroh://{}", "a8e13ae1".repeat(8));
        assert_eq!(short_address(&origin), "iroh://a8e13ae1…");
        assert_eq!(short_address(&format!("{origin}/")), "iroh://a8e13ae1…");
        assert_eq!(
            short_address("https://studio.example.ts.net"),
            "https://studio.example.ts.net"
        );
        assert!(is_legacy_tailscale("https://studio.example.ts.net"));
        assert!(!is_legacy_tailscale(&origin));
    }
}
