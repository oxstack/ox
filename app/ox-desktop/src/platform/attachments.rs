//! Read desktop selections into bounded attachment payloads for the host.
use base64::{Engine, engine::general_purpose::STANDARD};
use ox_desk_core::mentions::{
    ImageInput, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES, upload_bytes, valid_upload_name,
};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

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

/// Read a screenshot PNG from disk, strictly refusing symlinks (`O_NOFOLLOW`),
/// non-regular files, empty/oversize payloads, and invalid PNG headers.
pub(crate) fn read_validated_png_file(path: &Path) -> Result<Vec<u8>, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("Cannot open screenshot {}: {error}", path.display()))?;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    if !meta.is_file() {
        return Err("Screenshot must be a regular file.".into());
    }
    if meta.len() == 0 {
        return Err("Screenshot file is empty.".into());
    }
    if meta.len() > MAX_UPLOAD_BYTES as u64 {
        return Err(LIMIT.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_UPLOAD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    ox_desk_core::host_protocol::WorkspacePng::validate_attachment(&bytes, MAX_UPLOAD_BYTES)?;
    Ok(bytes)
}

/// Validate raw PNG screenshot bytes and encode them as a composer attachment
/// within the thread's attachment count and byte budget.
pub(crate) fn encode_validated_png_screenshot(
    bytes: &[u8],
    existing: &[ImageInput],
    inline_images: bool,
    documents: bool,
) -> Result<ImageInput, String> {
    ox_desk_core::host_protocol::WorkspacePng::validate_attachment(bytes, MAX_UPLOAD_BYTES)?;
    let input = if inline_images {
        encode("image/png", bytes)
    } else if documents {
        ImageInput::Document {
            name: "browser-preview.png".into(),
            data: STANDARD.encode(bytes).into(),
        }
    } else {
        return Err("This session cannot accept screenshot attachments.".into());
    };
    check_draft(existing, std::slice::from_ref(&input))?;
    Ok(input)
}

/// Attach a validated PNG screenshot into `owner`'s composer draft without
/// auto-sending, preserving existing draft text, context chips, and image chips.
pub(crate) fn attach_png_screenshot_to_store(
    store: &mut ox_desk_core::store::Store,
    owner: Option<&str>,
    png_bytes: &[u8],
) -> Result<(), String> {
    let can_stage = match owner {
        Some(id) => store.can_compose(Some(id)) || store.can_queue(id),
        None => store.can_compose(None),
    };
    if !can_stage {
        return Err("Wait for the composer to be ready, then attach the screenshot.".into());
    }
    let inline_images = store.replica_can_attach_image(owner);
    let documents = store.replica_can_attach_file(owner);
    let input = encode_validated_png_screenshot(
        png_bytes,
        store.draft_images(owner),
        inline_images,
        documents,
    )?;
    store.attach_image(owner, input);
    Ok(())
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

    fn tiny_valid_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([26, 42, 96, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn validated_png_file_rejects_symlinks_non_regular_non_png_and_accepts_valid_png() {
        let dir = tempfile::tempdir().unwrap();
        let valid_path = dir.path().join("preview.png");
        let valid_bytes = tiny_valid_png();
        std::fs::write(&valid_path, &valid_bytes).unwrap();
        assert_eq!(read_validated_png_file(&valid_path).unwrap(), valid_bytes);

        // Symlink must be refused by O_NOFOLLOW.
        let link_path = dir.path().join("symlink.png");
        std::os::unix::fs::symlink(&valid_path, &link_path).unwrap();
        assert!(read_validated_png_file(&link_path).is_err());

        // Directory (non-regular file) must be refused.
        assert!(read_validated_png_file(dir.path()).is_err());

        // Non-PNG content with .png extension must be refused.
        let fake_png = dir.path().join("not-a-png.png");
        std::fs::write(&fake_png, b"<html>not a png</html>").unwrap();
        assert!(read_validated_png_file(&fake_png).is_err());

        // Empty file must be refused.
        let empty_png = dir.path().join("empty.png");
        std::fs::write(&empty_png, b"").unwrap();
        assert!(read_validated_png_file(&empty_png).is_err());
    }

    #[test]
    fn attaching_screenshot_preserves_existing_draft_text_context_chips_and_enforces_bounds() {
        use ox_desk_core::{
            host_protocol::{Cursor, Scope, ScopeState, Server},
            links::LinkEvent,
            mentions::ComposerContext,
            runtime::Route,
            store::{Profile, Store},
        };

        let route = Route::CODEX_SUBSCRIPTION;
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: route.clone(),
                provider: "openai".into(),
            },
            |_, _| Ok("sent".into()),
        );
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: Scope {
                    project: "/p".into(),
                    route,
                },
                connection: "ready".into(),
                capabilities: vec!["start".into(), "attach_image".into()],
                sessions: vec![],
                asks: vec![],
                transcripts: Default::default(),
                detail: serde_json::json!({}),
                synced: Default::default(),
            }],
        })));

        // Seed existing draft text, Wave 1 PR 1A context chip, and an existing image attachment.
        store.edit(None, "Check the header spacing against the mock".into());
        store
            .contexts_mut(None)
            .push(ComposerContext::MessageQuote {
                role: "assistant".into(),
                excerpt: "Keep the 4px grid".into(),
            });
        let png = tiny_valid_png();
        let first_chip = encode("image/png", &png);
        store.attach_image(None, first_chip.clone());

        attach_png_screenshot_to_store(&mut store, None, &png).unwrap();
        assert_eq!(
            store.draft(None),
            "Check the header spacing against the mock"
        );
        assert_eq!(store.contexts(None).len(), 1);
        assert_eq!(store.contexts(None)[0].excerpt(), "Keep the 4px grid");
        assert_eq!(store.draft_images(None).len(), 2);
        assert_eq!(store.draft_images(None)[0], first_chip);
        assert!(
            !store.has_pending_turn(),
            "attaching a screenshot must never auto-send the composer draft"
        );

        // Fill up to MAX_UPLOAD_FILES and confirm the 11th screenshot is rejected without losing existing draft/chips.
        while store.draft_images(None).len() < MAX_UPLOAD_FILES {
            attach_png_screenshot_to_store(&mut store, None, &png).unwrap();
        }
        assert!(attach_png_screenshot_to_store(&mut store, None, &png).is_err());
        assert_eq!(store.draft_images(None).len(), MAX_UPLOAD_FILES);
        assert_eq!(
            store.draft(None),
            "Check the header spacing against the mock"
        );
        assert_eq!(store.contexts(None).len(), 1);
    }
}
