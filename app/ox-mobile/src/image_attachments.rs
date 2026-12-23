use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_desk_core::mentions::ImageInput;

pub(crate) use ox_desk_core::mentions::{
    MAX_UPLOAD_BYTES as MAX_BYTES, MAX_UPLOAD_FILES as MAX_IMAGES,
};

pub(crate) const LIMIT_MESSAGE: &str = "Choose up to 10 attachments totaling 24 MiB or less.";

pub(crate) fn remaining(images: &[ImageInput]) -> usize {
    if images.len() >= MAX_IMAGES {
        return 0;
    }
    images.iter().fold(MAX_BYTES, |left, image| {
        let payload = match image {
            ImageInput::Clipboard(_, url) => url.split_once(',').map(|(_, data)| data),
            ImageInput::Document { data, .. } => Some(data.as_ref()),
            ImageInput::File(_) => None,
        };
        let used = payload.map_or(MAX_BYTES, |data| {
            (data.len() / 4 * 3).saturating_sub(
                data.bytes()
                    .rev()
                    .take(2)
                    .take_while(|b| *b == b'=')
                    .count(),
            )
        });
        left.saturating_sub(used)
    })
}

/// The name a pasted image is sent under when the host takes files and not
/// inline images. The clipboard has none.
pub(crate) fn pasted_name(bytes: &[u8]) -> Option<String> {
    let extension = image_mime(bytes)?.strip_prefix("image/")?;
    Some(format!("Pasted image.{extension}"))
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [137, b'P', b'N', b'G', 13, 10, 26, 10, ..] => Some("image/png"),
        [255, 216, 255, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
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
        ] => Some("image/webp"),
        _ => None,
    }
}

pub(crate) fn encode(
    bytes: &[u8],
    budget: usize,
    document_name: Option<&str>,
    inline_images: bool,
) -> Result<ImageInput, &'static str> {
    if bytes.len() > budget.min(MAX_BYTES) {
        return Err(LIMIT_MESSAGE);
    }
    let Some(mime) = image_mime(bytes).filter(|_| inline_images) else {
        let name = document_name.ok_or("Choose a PNG, JPEG, GIF, or WebP image.")?;
        if !ox_desk_core::mentions::valid_upload_name(name) {
            return Err("Rename this file and choose it again.");
        }
        return Ok(ImageInput::Document {
            name: name.into(),
            data: STANDARD.encode(bytes).into(),
        });
    };
    let mut url = format!("data:{mime};base64,");
    STANDARD.encode_string(bytes, &mut url);
    Ok(ImageInput::Clipboard(mime.into(), url.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_keep_their_name_and_share_the_image_budget() {
        let data = b"%PDF-1.7";
        let doc = encode(data, data.len(), Some("Plan.pdf"), true).unwrap();
        assert_eq!(
            remaining(std::slice::from_ref(&doc)),
            MAX_BYTES - data.len()
        );
        assert!(
            matches!(doc, ImageInput::Document { name, data: encoded } if name == "Plan.pdf" && encoded.as_ref() == STANDARD.encode(data))
        );
    }

    #[test]
    fn a_pasted_image_becomes_a_named_file_on_a_host_without_inline_images() {
        let png = b"\x89PNG\r\n\x1a\nfixture";
        let name = pasted_name(png);
        assert_eq!(name.as_deref(), Some("Pasted image.png"));
        assert!(matches!(
            encode(png, png.len(), name.as_deref(), true),
            Ok(ImageInput::Clipboard(..))
        ));
        assert!(matches!(
            encode(png, png.len(), name.as_deref(), false),
            Ok(ImageInput::Document { name, .. }) if name == "Pasted image.png"
        ));
        assert_eq!(pasted_name(b"<svg/>"), None);
    }

    #[test]
    fn attachments_are_bounded_and_carry_only_device_bytes() {
        let png = b"\x89PNG\r\n\x1a\nfixture";
        assert!(encode(png, png.len() - 1, None, true).is_err());
        assert!(encode(b"<svg>image</svg>", MAX_BYTES, None, true).is_err());
        let image = encode(png, png.len(), None, true).unwrap();
        let expected = format!("data:image/png;base64,{}", STANDARD.encode(png));
        assert!(
            matches!(&image, ImageInput::Clipboard(mime, url) if mime == "image/png" && url.as_ref() == expected)
        );
        assert_eq!(
            remaining(std::slice::from_ref(&image)),
            MAX_BYTES - png.len()
        );
        assert_eq!(remaining(&vec![image; MAX_IMAGES]), 0);
    }
}
