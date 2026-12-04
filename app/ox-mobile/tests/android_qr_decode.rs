//! The Android camera frame bridge is compiled only into the Android library, so
//! include the pure decoder wrapper directly and feed it QR images produced by
//! the same `qrcode` crate the host uses for its pairing invitation.

#[path = "../src/qr_decode.rs"]
mod qr_decode;

use qr_decode::{Decoded, bounded_frame_pixels, decode_pairing_invitation};
use qrcode::{Color, QrCode};

fn render(text: &str, scale: usize, quiet: usize) -> (Vec<u8>, usize, usize) {
    let code = QrCode::new(text.as_bytes()).expect("encode QR");
    let modules = code.width();
    let colors = code.to_colors();
    let side = (modules + quiet * 2) * scale;
    let mut pixels = vec![255u8; side * side];
    for y in 0..modules {
        for x in 0..modules {
            if colors[y * modules + x] != Color::Dark {
                continue;
            }
            for dy in 0..scale {
                let row = ((y + quiet) * scale + dy) * side;
                for dx in 0..scale {
                    pixels[row + (x + quiet) * scale + dx] = 0;
                }
            }
        }
    }
    (pixels, side, side)
}

#[test]
fn decodes_the_pairing_invitation_the_host_prints() {
    let link = format!("https://build.tail.ts.net:8443/#pair={}", "a".repeat(43));
    let (pixels, width, height) = render(&link, 4, 4);
    match decode_pairing_invitation(&pixels, width, height) {
        Decoded::Pairing(text) => assert_eq!(text, link),
        other => panic!("expected the pairing invitation, got {other:?}"),
    }
}

#[test]
fn decodes_a_host_key_invitation_shown_light_on_dark() {
    // A terminal with a dark theme prints the block characters light on dark.
    let link = format!("iroh://{}/#pair={}", "a8".repeat(32), "b".repeat(43));
    let (pixels, width, height) = render(&link, 4, 4);
    let inverted: Vec<u8> = pixels.iter().map(|value| 255 - value).collect();
    for frame in [&pixels, &inverted] {
        match decode_pairing_invitation(frame, width, height) {
            Decoded::Pairing(text) => assert_eq!(text, link),
            other => panic!("expected the pairing invitation, got {other:?}"),
        }
    }
}

#[test]
fn an_inverted_code_that_is_not_an_invitation_is_still_refused() {
    let (pixels, width, height) = render("https://example.com/not-a-pairing-link", 4, 4);
    let inverted: Vec<u8> = pixels.iter().map(|value| 255 - value).collect();
    assert_eq!(
        decode_pairing_invitation(&inverted, width, height),
        Decoded::NotPairing
    );
}

#[test]
fn rejects_a_qr_code_that_is_not_a_pairing_invitation() {
    let (pixels, width, height) = render("https://example.com/not-a-pairing-link", 4, 4);
    assert_eq!(
        decode_pairing_invitation(&pixels, width, height),
        Decoded::NotPairing
    );
}

#[test]
fn rejects_frames_without_a_qr_code() {
    let pixels = vec![255u8; 320 * 240];
    assert_eq!(
        decode_pairing_invitation(&pixels, 320, 240),
        Decoded::NoCode
    );
}

#[test]
fn rejects_unbounded_or_short_frames() {
    let pixels = vec![0u8; 32];
    assert_eq!(decode_pairing_invitation(&pixels, 4097, 1), Decoded::NoCode);
    assert_eq!(decode_pairing_invitation(&pixels, 0, 0), Decoded::NoCode);
    assert_eq!(decode_pairing_invitation(&pixels, 8, 8), Decoded::NoCode);
}

#[test]
fn frame_bounds_cover_the_camera_sizes_and_reject_oversized_frames() {
    assert_eq!(bounded_frame_pixels(1280, 720), Some(921_600));
    assert_eq!(bounded_frame_pixels(4096, 1024), Some(4_194_304));
    assert_eq!(bounded_frame_pixels(4097, 1), None);
    assert_eq!(bounded_frame_pixels(2048, 2049), None);
}
