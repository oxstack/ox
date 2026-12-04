use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_desk_core::mentions::ImageInput;

pub(crate) const MAX_IMAGES: usize = 4;
pub(crate) const MAX_BYTES: usize = 6 * 1024 * 1024;

pub(crate) fn remaining(images: &[ImageInput]) -> usize {
    if images.len() >= MAX_IMAGES {
        return 0;
    }
    images.iter().fold(MAX_BYTES, |left, image| {
        let used = match image {
            ImageInput::Clipboard(_, data) => data.split_once(',').map_or(MAX_BYTES, |(_, b64)| {
                (b64.len() / 4 * 3).saturating_sub(
                    b64.bytes()
                        .rev()
                        .take_while(|&byte| byte == b'=')
                        .count()
                        .min(2),
                )
            }),
            ImageInput::File(_) => MAX_BYTES,
        };
        left.saturating_sub(used)
    })
}

pub(crate) fn encode(bytes: &[u8], budget: usize) -> Result<ImageInput, &'static str> {
    if bytes.len() > budget.min(MAX_BYTES) {
        return Err("Choose up to four images totaling 6 MiB or less.");
    }
    let mime = match bytes {
        [137, b'P', b'N', b'G', 13, 10, 26, 10, ..] => "image/png",
        [255, 216, 255, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => return Err("Choose a PNG, JPEG, GIF, or WebP image."),
    };
    let mut url = format!("data:{mime};base64,");
    STANDARD.encode_string(bytes, &mut url);
    Ok(ImageInput::Clipboard(mime.into(), url.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_are_bounded_and_carry_only_device_bytes() {
        let png = b"\x89PNG\r\n\x1a\nfixture";
        assert!(encode(png, png.len() - 1).is_err());
        assert!(encode(b"<svg>image</svg>", MAX_BYTES).is_err());
        let image = encode(png, png.len()).unwrap();
        let expected = format!("data:image/png;base64,{}", STANDARD.encode(png));
        assert_eq!(image.wire()["url"], expected);
        assert_eq!(
            remaining(std::slice::from_ref(&image)),
            MAX_BYTES - png.len()
        );
        assert_eq!(remaining(&vec![image; MAX_IMAGES]), 0);
    }
}
