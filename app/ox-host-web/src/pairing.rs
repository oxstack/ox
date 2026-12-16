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
    /// A host link whose agents may open shells and run commands here,
    /// unattended. Separate from `worker` and from a device's `terminal`:
    /// neither implies it, and it implies neither. A host of the previous
    /// release does not know it, so an invitation with it is sent in a
    /// request that host refuses (see `admin::Request::pair`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub commands: bool,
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
        commands: false,
    };
    pub const NONE: Self = Self {
        device: false,
        terminal: false,
        worker: false,
        commands: false,
    };
    /// A device invitation, with or without terminal access: what the
    /// previous release's administration socket expresses without `grants`.
    pub fn legacy_device(&self) -> bool {
        self.device && !self.host_link()
    }
    /// Whether this grants a link to another OX host: workers, commands or
    /// both. Such a link is redeemed with [`Role::Worker`].
    pub fn host_link(self) -> bool {
        self.worker || self.commands
    }
    /// Whether this grants `role`.
    pub fn allows(self, role: Role) -> bool {
        match role {
            Role::Device => self.device,
            Role::Worker => self.host_link(),
        }
    }
    /// The same grants with `role` added. Used to record which roles of an
    /// invitation were redeemed, so a host link marks both of its grants.
    pub fn with(mut self, role: Role) -> Self {
        match role {
            Role::Device => self.device = true,
            Role::Worker => {
                self.worker = true;
                self.commands = true;
            }
        }
        self
    }
    /// At least one role, and terminal access only for a device.
    pub fn valid(self) -> bool {
        (self.device || self.host_link()) && (!self.terminal || self.device)
    }
}

/// The role one redemption of an invitation asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A phone or desktop that operates the host.
    Device,
    /// Another OX host linked to this one: it launches workers here, runs
    /// commands here, or both, as the invitation granted. The wire name stays
    /// `worker` because hosts of earlier releases know only that one.
    Worker,
}

pub const IROH_SCHEME: &str = "iroh://";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum RelayBrand {
    Ox,
    Oxe,
}

impl RelayBrand {
    pub(crate) fn from_address(address: &str) -> Option<Self> {
        [Self::Ox, Self::Oxe]
            .into_iter()
            .find(|brand| address.starts_with(brand.scheme()))
    }

    fn scheme(self) -> &'static str {
        match self {
            Self::Ox => "ox://",
            Self::Oxe => "oxe://",
        }
    }

    #[cfg(feature = "client")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ox => "ox",
            Self::Oxe => "oxe",
        }
    }

    pub(crate) fn share_origin(self, origin: &str) -> String {
        origin.replacen(IROH_SCHEME, self.scheme(), 1)
    }
}

pub(crate) fn branded_origin(origin: &str) -> String {
    RelayBrand::Ox.share_origin(origin)
}

/// Normalize either sharing scheme to the stored origin for this host key.
pub fn iroh_origin(input: &str) -> Option<String> {
    let input = input.trim_end_matches('/');
    let key = input
        .strip_prefix(IROH_SCHEME)
        .or_else(|| input.strip_prefix(RelayBrand::from_address(input)?.scheme()))?;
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
    let address = address.trim();
    let origin = iroh_origin(address)
        .ok_or_else(|| io::Error::other("Enter the address printed by ox host pair."))?;
    Ok(match RelayBrand::from_address(address) {
        Some(brand) => brand.share_origin(&origin),
        None => origin,
    })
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
