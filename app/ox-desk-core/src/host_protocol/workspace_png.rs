use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::{
    fmt,
    io::{self, Read},
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_PIXELS: u64 = 4096 * 2160;

/// Compressed bytes for one static image, with bounds on transfer and pixel count.
#[derive(Clone, PartialEq, Eq)]
pub struct WorkspacePng {
    bytes: Vec<u8>,
    dimensions: (u32, u32),
}

fn dimensions(prefix: &[u8]) -> Option<(u32, u32)> {
    if !prefix.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(prefix.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(prefix.get(20..24)?.try_into().ok()?);
    let pixels = u64::from(width) * u64::from(height);
    (width <= 8192 && height <= 8192 && (1..=MAX_PIXELS).contains(&pixels))
        .then_some((width, height))
}

impl WorkspacePng {
    /// Validate that `bytes` is a non-empty static PNG image within `max_bytes`
    /// with valid PNG signature, IHDR dimensions, IDAT payload, and IEND trailer.
    pub fn validate_attachment(bytes: &[u8], max_bytes: usize) -> Result<(u32, u32), &'static str> {
        if bytes.is_empty() {
            return Err("Screenshot file is empty.");
        }
        if bytes.len() > max_bytes {
            return Err("Choose up to 10 attachments totaling 24 MiB or less.");
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
            return Err("Screenshot is not a valid PNG image.");
        }
        let width = u32::from_be_bytes(
            bytes
                .get(16..20)
                .and_then(|s| s.try_into().ok())
                .ok_or("Screenshot has an incomplete PNG header.")?,
        );
        let height = u32::from_be_bytes(
            bytes
                .get(20..24)
                .and_then(|s| s.try_into().ok())
                .ok_or("Screenshot has an incomplete PNG header.")?,
        );
        let pixels = u64::from(width) * u64::from(height);
        if width == 0 || height == 0 || width > 8192 || height > 8192 || pixels > 8192 * 8192 {
            return Err("Screenshot PNG dimensions are out of bounds.");
        }
        let mut chunks = bytes
            .get(33..)
            .ok_or("Screenshot PNG is truncated before image data.")?;
        let mut has_data = false;
        loop {
            let length = u32::from_be_bytes(
                chunks
                    .get(..4)
                    .and_then(|s| s.try_into().ok())
                    .ok_or("Screenshot PNG has a truncated chunk header.")?,
            ) as usize;
            let kind = chunks
                .get(4..8)
                .ok_or("Screenshot PNG has a truncated chunk type.")?;
            let step = length
                .checked_add(12)
                .ok_or("Screenshot PNG chunk length overflowed.")?;
            chunks = chunks
                .get(step..)
                .ok_or("Screenshot PNG chunk extends past end of file.")?;
            match kind {
                b"acTL" | b"IHDR" => return Err("Screenshot must be a single static PNG image."),
                b"IDAT" => has_data |= length != 0,
                b"IEND" if length == 0 && chunks.is_empty() && has_data => break,
                b"IEND" => return Err("Screenshot PNG has trailing bytes or missing image data."),
                _ => {}
            }
        }
        Ok((width, height))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let dimensions = dimensions(&bytes)?;
        let _ = Self::validate_attachment(&bytes, MAX_BYTES).ok()?;
        Some(Self { bytes, dimensions })
    }

    /// Continue the already-open file only for a previewable image. Ordinary
    /// text and binary files keep their original read budget.
    pub fn read_after_prefix(
        prefix: &[u8],
        remaining: impl Read,
        total_bytes: u64,
    ) -> io::Result<Option<Self>> {
        if total_bytes > MAX_BYTES as u64
            || prefix.len() as u64 > total_bytes
            || dimensions(prefix).is_none()
        {
            return Ok(None);
        }
        let mut bytes = Vec::with_capacity(total_bytes as usize);
        bytes.extend_from_slice(prefix);
        let available = total_bytes - prefix.len() as u64;
        if available != 0 {
            remaining.take(available + 1).read_to_end(&mut bytes)?;
        }
        if bytes.len() as u64 != total_bytes {
            return Ok(None);
        }
        Ok(Self::from_bytes(bytes))
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.dimensions
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl fmt::Debug for WorkspacePng {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspacePng")
            .field("dimensions", &self.dimensions)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

impl Serialize for WorkspacePng {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(&self.bytes, &STANDARD))
    }
}

impl<'de> Deserialize<'de> for WorkspacePng {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A JSON frame already owns its base64 string. Borrow it while decoding.
        #[derive(Deserialize)]
        struct Encoded<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);
        let Encoded(encoded) = Encoded::deserialize(deserializer)?;
        if encoded.len() > MAX_BYTES.div_ceil(3) * 4 {
            return Err(D::Error::custom("PNG preview exceeds byte limit"));
        }
        let bytes = STANDARD
            .decode(encoded.as_bytes())
            .map_err(D::Error::custom)?;
        Self::from_bytes(bytes)
            .ok_or_else(|| D::Error::custom("Invalid or unsupported PNG preview"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A one-pixel RGB PNG, including its complete IDAT and IEND.
    const STILL: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 48, 79, 105, 6, 0,
        1, 244, 1, 31, 9, 190, 183, 128, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    #[test]
    fn png_preview_round_trips_after_a_split_read() {
        let (prefix, tail) = STILL.split_at(35);
        let png = WorkspacePng::read_after_prefix(prefix, tail, STILL.len() as u64)
            .unwrap()
            .unwrap();
        assert_eq!(png.dimensions(), (1, 1));
        let wire = serde_json::to_string(&png).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkspacePng>(&wire)
                .unwrap()
                .into_bytes(),
            STILL
        );
        assert!(
            WorkspacePng::read_after_prefix(prefix, &tail[..2], STILL.len() as u64)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn declines_oversize_animated_and_incomplete_pngs() {
        let mut huge = STILL.to_vec();
        huge[16..20].copy_from_slice(&8193_u32.to_be_bytes());
        assert!(WorkspacePng::from_bytes(huge).is_none());
        let mut animated = STILL.to_vec();
        animated[37..41].copy_from_slice(b"acTL");
        assert!(WorkspacePng::from_bytes(animated).is_none());
        assert!(WorkspacePng::from_bytes(STILL[..STILL.len() - 1].to_vec()).is_none());
        assert!(
            WorkspacePng::read_after_prefix(STILL, io::empty(), MAX_BYTES as u64 + 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn accepts_legacy_metadata_and_omits_absent_png() {
        let file: crate::host_protocol::WorkspaceFile = serde_json::from_value(
            serde_json::json!({"path": "/workspace/image.png", "is_binary": true}),
        )
        .unwrap();
        assert!(file.png.is_none());
        assert!(serde_json::to_value(file).unwrap().get("png").is_none());
    }
}
