//! Android luminance-frame decode wrapper around the maintained `quircs` crate.
//!
//! The camera Activity hands over one bounded grayscale frame at a time. This
//! module never logs frame contents or decoded payloads: a payload leaves the
//! process only through the pairing form after the shared invitation validation
//! accepts it.

use ox_host_web::client::Invitation;
use quircs::Quirc;
use std::cell::RefCell;

/// The camera Activity asks for at most 1280x960. These are the hard bounds the
/// JNI bridge enforces before copying a caller-supplied frame into Rust, so a
/// bad caller cannot turn a decode call into an unbounded allocation.
const MAX_FRAME_SIDE: usize = 4096;
const MAX_FRAME_PIXELS: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decoded {
    NoCode,
    NotPairing,
    Pairing(String),
}

thread_local! {
    // quircs reuses its internal grid between identify calls.
    static DECODER: RefCell<Quirc> = RefCell::new(Quirc::new());
    // The inverted copy of a frame, reused between frames.
    static INVERTED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Decode one 8-bit luminance frame and accept it only when it is an OX pairing
/// invitation. The gate matches the iOS adapter: an `https://` origin with a
/// `#pair=` fragment that `Invitation::parse` accepts.
///
/// A code shown light on dark, as a terminal with a dark theme prints it, is
/// read too: quircs only finds dark modules on a light background, so a frame
/// with no code is tried again inverted. The iPhone scanner reads both.
pub(crate) fn decode_pairing_invitation(luminance: &[u8], width: usize, height: usize) -> Decoded {
    let Some(pixels) = bounded_frame_pixels(width, height) else {
        return Decoded::NoCode;
    };
    let Some(luminance) = luminance.get(..pixels) else {
        return Decoded::NoCode;
    };
    match decode_frame(luminance, width, height) {
        Decoded::NoCode => INVERTED.with_borrow_mut(|inverted| {
            inverted.clear();
            inverted.extend(luminance.iter().map(|value| 255 - value));
            decode_frame(inverted, width, height)
        }),
        decoded => decoded,
    }
}

fn decode_frame(luminance: &[u8], width: usize, height: usize) -> Decoded {
    DECODER.with_borrow_mut(|decoder| {
        let mut saw_other_code = false;
        for code in decoder.identify(width, height, luminance) {
            let Ok(code) = code else {
                continue;
            };
            let Ok(decoded) = code.decode() else {
                continue;
            };
            let Ok(text) = String::from_utf8(decoded.payload) else {
                saw_other_code = true;
                continue;
            };
            if is_pairing_invitation(&text) {
                return Decoded::Pairing(text);
            }
            saw_other_code = true;
        }
        if saw_other_code {
            Decoded::NotPairing
        } else {
            Decoded::NoCode
        }
    })
}

/// The number of luminance bytes the frame bridge may copy for these
/// dimensions, or `None` when the frame is outside the decoder's bounds.
pub(crate) fn bounded_frame_pixels(width: usize, height: usize) -> Option<usize> {
    let pixels = width.checked_mul(height)?;
    (width > 0
        && height > 0
        && width <= MAX_FRAME_SIDE
        && height <= MAX_FRAME_SIDE
        && pixels <= MAX_FRAME_PIXELS)
        .then_some(pixels)
}

pub(crate) fn is_pairing_invitation(text: &str) -> bool {
    Invitation::is_qr_payload(text)
}
