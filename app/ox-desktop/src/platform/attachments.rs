//! Read desktop selections into bounded attachment payloads for the host.
use base64::{Engine, engine::general_purpose::STANDARD};
use ox_desk_core::mentions::{
    ImageInput, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES, upload_bytes, valid_upload_name,
};
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::PathBuf, sync::Arc};

const LIMIT: &str = "Choose up to 10 attachments totaling 24 MiB or less.";

pub(crate) fn check_limits(count: usize, bytes: usize) -> Result<(), String> {
    if count > MAX_UPLOAD_FILES || bytes > MAX_UPLOAD_BYTES {
        Err(LIMIT.into())
    } else {
        Ok(())
    }
}

pub(crate) fn encode(mime: &str, bytes: &[u8]) -> ImageInput {
    ImageInput::Clipboard(
        mime.into(),
        Arc::from(format!("data:{mime};base64,{}", STANDARD.encode(bytes))),
    )
}

pub(crate) fn read_files(
    paths: &[PathBuf],
    inline_images: bool,
    documents: bool,
) -> Result<Vec<ImageInput>, String> {
    check_limits(paths.len(), 0)?;
    let mut images = Vec::with_capacity(paths.len());
    let mut remaining = MAX_UPLOAD_BYTES;
    for path in paths {
        let extension = path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let heic = inline_images && matches!(extension.as_str(), "heic" | "heif");
        let mime = match extension.as_str() {
            "png" | "heic" | "heif" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            _ => None,
        }
        .filter(|_| inline_images);
        let name = path.file_name().and_then(|name| name.to_str());
        if mime.is_none() {
            if !documents {
                return Err("This host accepts image attachments only. Choose a PNG, JPEG, GIF, WebP or HEIC image.".into());
            }
            if !name.is_some_and(valid_upload_name) {
                return Err("Rename this file and choose it again.".into());
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Choose a regular file.".into());
        }
        let bytes = if heic {
            if meta.len() > 20 * 1024 * 1024 {
                return Err("Choose a HEIC image of 20 MiB or less.".into());
            }
            super::convert_heic_to_png(path)?
        } else {
            if meta.len() > remaining as u64 {
                return Err(LIMIT.into());
            }
            let mut bytes = Vec::new();
            file.take(remaining as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            bytes
        };
        if mime.is_some() && bytes.is_empty() {
            return Err(format!("{} is empty.", path.display()));
        }
        remaining = remaining.checked_sub(bytes.len()).ok_or(LIMIT)?;
        images.push(if let Some(mime) = mime {
            encode(mime, &bytes)
        } else {
            ImageInput::Document {
                name: name.expect("validated filename").into(),
                data: STANDARD.encode(&bytes).into(),
            }
        });
    }
    Ok(images)
}

pub(crate) fn check_draft(existing: &[ImageInput], added: &[ImageInput]) -> Result<(), String> {
    let mut total = 0;
    for image in existing.iter().chain(added) {
        let size = match image {
            ImageInput::Clipboard(_, url) => url
                .split_once(',')
                .and_then(|(_, data)| (!data.is_empty()).then_some(data))
                .and_then(upload_bytes),
            ImageInput::Document { data, .. } => upload_bytes(data),
            ImageInput::File(_) => {
                return Err("Select this attachment on the desktop again.".into());
            }
        };
        total += size.ok_or("Invalid attachment data")?;
    }
    check_limits(existing.len() + added.len(), total)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_picks_follow_the_hosts_image_and_document_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("project notes.pdf");
        let png = dir.path().join("screen.png");
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        std::fs::write(&png, b"png").unwrap();
        let picks = [pdf, png.clone()];
        assert!(read_files(&picks, true, false).is_err());
        let inputs = read_files(&picks, true, true).unwrap();
        assert!(
            matches!(inputs.as_slice(), [ImageInput::Document { name, data }, ImageInput::Clipboard(mime, _)]
            if name == "project notes.pdf" && STANDARD.decode(data.as_bytes()).unwrap() == b"%PDF-1.7" && mime == "image/png")
        );
        assert!(
            check_draft(
                &inputs,
                &[encode("image/png", &vec![0; MAX_UPLOAD_BYTES - 11])]
            )
            .is_ok()
        );
        assert!(
            check_draft(
                &inputs,
                &[encode("image/png", &vec![0; MAX_UPLOAD_BYTES - 10])]
            )
            .is_err()
        );
        assert!(
            matches!(read_files(&[png], false, true).unwrap().as_slice(),
            [ImageInput::Document { name, data }] if name == "screen.png" && STANDARD.decode(data.as_bytes()).unwrap() == b"png")
        );
    }

    #[test]
    fn remote_drop_contains_bytes_and_shares_the_paste_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("selection.PNG");
        std::fs::write(&path, b"abcd").unwrap();
        let images = read_files(&[path], true, false).unwrap();
        assert!(
            matches!(images.as_slice(), [ImageInput::Clipboard(mime, url)] if mime == "image/png" && url.as_ref() == "data:image/png;base64,YWJjZA==")
        );
        assert!(
            check_draft(
                &images,
                &[encode("image/png", &vec![0; MAX_UPLOAD_BYTES - 4])]
            )
            .is_ok()
        );
        assert!(
            check_draft(
                &images,
                &[encode("image/png", &vec![0; MAX_UPLOAD_BYTES - 3])]
            )
            .is_err()
        );
        assert!(check_draft(&vec![images[0].clone(); MAX_UPLOAD_FILES], &images).is_err());
    }
}
