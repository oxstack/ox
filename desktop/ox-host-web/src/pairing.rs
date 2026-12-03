//! Shared Tailscale origins and pairing codes.

#[cfg(feature = "client")]
use std::io;

pub fn origin(input: &str) -> Option<String> {
    let u = url::Url::parse(input).ok()?;
    let host = u.host_str()?;
    (u.scheme() == "https"
        && host.ends_with(".ts.net")
        && host.len() > 7
        && u.username().is_empty()
        && u.password().is_none()
        && u.path() == "/"
        && u.query().is_none()
        && u.fragment().is_none()
        && input.trim_end_matches('/') == u.origin().ascii_serialization())
    .then(|| u.origin().ascii_serialization())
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

pub const DEFAULT_HTTPS_PORT: u16 = 8443;

#[cfg(feature = "client")]
pub(crate) fn window_origin(address: &str) -> io::Result<String> {
    let address = address.trim().trim_end_matches('/');
    let with_scheme = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let with_port = if with_scheme.trim_start_matches("https://").contains(':') {
        with_scheme
    } else {
        format!("{with_scheme}:{}", DEFAULT_HTTPS_PORT)
    };
    origin(&with_port).ok_or_else(|| {
        io::Error::other("Enter the HTTPS .ts.net address of a host that is waiting.")
    })
}
