//! Opaque references to one live approval ask.
//!
//! A reference is derived only from the host engine's live ask token. Ids,
//! thread names, titles and other content are never hashed: they can be chosen
//! by a user or reused by a later ask, while the host mints a fresh token for
//! every ask generation (`engine.rs::nonce`, 32 lowercase hexadecimal bytes).
//!
//! The derivation lives here so the host's notification sender and the paired
//! app compare exactly the same value. Both compile this module with the
//! `client` feature; the app only sees the opaque reference.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use sha2::{Digest, Sha256};

/// Domain separation for this use of SHA-256. Changing it invalidates every
/// reference already handed to a relay or saved in a notification.
const DOMAIN: &[u8] = b"ox.approval_ref.v1\0";

/// The token is the engine's 16 random bytes rendered as lowercase hex.
pub const TOKEN_LEN: usize = 32;
/// Base64url of one SHA-256 digest, without padding.
pub const REF_LEN: usize = 43;

/// Derive the opaque reference for a live ask token.
///
/// `None` for anything that is not exactly one engine token. Callers must not
/// fall back to hashing an id or content: a missing or unsupported token means
/// the ask cannot be addressed from a notification.
pub fn ask_ref(token: &str) -> Option<String> {
    if token.len() != TOKEN_LEN
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return None;
    }
    let mut digest = Sha256::new();
    digest.update(DOMAIN);
    digest.update(token.as_bytes());
    Some(B64.encode(digest.finalize()))
}

/// Whether `value` is exactly one canonical 43-character base64url SHA-256.
///
/// Re-encoding rejects non-canonical spellings, such as padding or trailing
/// bits that decode to the same 32 bytes.
pub fn is_ref(value: &str) -> bool {
    value.len() == REF_LEN
        && B64
            .decode(value)
            .ok()
            .filter(|bytes| bytes.len() == 32)
            .is_some_and(|bytes| B64.encode(bytes) == value)
}

/// Whether a live ask token produced `reference`.
pub fn matches(token: &str, reference: &str) -> bool {
    ask_ref(token).is_some_and(|derived| derived == reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(byte: u8) -> String {
        format!("{byte:02x}").repeat(16)
    }

    #[test]
    fn derivation_is_domain_separated_deterministic_and_exactly_43_base64url_characters() {
        let first = ask_ref(&token(0x1a)).unwrap();
        let second = ask_ref(&token(0x1b)).unwrap();
        assert_eq!(first, ask_ref(&token(0x1a)).unwrap());
        assert_ne!(first, second);
        assert_eq!(first.len(), REF_LEN);
        assert!(is_ref(&first) && is_ref(&second));
        // The domain separator is what keeps this from being a bare token digest.
        let bare = B64.encode(Sha256::digest(token(0x1a).as_bytes()));
        assert_ne!(first, bare);
        assert!(matches(&token(0x1a), &first));
        // A rotated ask token is a different ask and cannot open the old tap.
        assert!(!matches(&token(0x1b), &first));
    }

    #[test]
    fn only_live_engine_tokens_are_hashed() {
        for invalid in [
            "",
            "0",
            &"a".repeat(31),
            &"a".repeat(33),
            &"A".repeat(32),
            &"g".repeat(32),
            &format!("{}!", "a".repeat(31)),
            "ask:ox-yolo-1",
            "thread-id",
            "a prompt",
        ] {
            assert!(ask_ref(invalid).is_none(), "hashed {invalid:?}");
            assert!(!matches(invalid, &B64.encode([0u8; 32])));
        }
    }

    #[test]
    fn malformed_and_noncanonical_references_are_rejected() {
        let valid = ask_ref(&token(0x42)).unwrap();
        assert!(is_ref(&valid));
        for invalid in [
            "",
            "0",
            &valid[..REF_LEN - 1],
            &format!("{valid}="),
            &format!("{valid}a"),
            &format!("{}!", &valid[..REF_LEN - 1]),
            "not_a_reference",
        ] {
            assert!(!is_ref(invalid), "accepted {invalid:?}");
        }
        // A different digest is a different (still well-formed) reference.
        let mut bytes = B64.decode(&valid).unwrap().to_vec();
        bytes[0] ^= 0x80;
        let changed = B64.encode(bytes);
        assert_ne!(changed, valid);
        assert!(is_ref(&changed));
    }
}
