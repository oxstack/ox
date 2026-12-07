//! Materialize files chosen on a paired device before sending its prompt to the runtime.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ox_desk_core::{
    actions::Action,
    mentions::{ImageInput, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES, upload_bytes, valid_upload_name},
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use tempfile::TempDir;

/// A submitted batch lives outside the project. Until the session host accepts the
/// action, the temporary directory owns every file and rolls back a partial upload.
pub(super) fn stage(state: &Path, action: &Action) -> io::Result<Option<(Action, TempDir)>> {
    let Action::SendImages(owner, text, inputs) = action else {
        return Ok(None);
    };
    if !inputs
        .iter()
        .any(|input| matches!(input, ImageInput::Document { .. }))
    {
        return Ok(None);
    }
    let invalid = || io::Error::other("Choose up to 10 files or images totaling 24 MiB or less.");
    if inputs.len() > MAX_UPLOAD_FILES {
        return Err(invalid());
    }
    let mut left = MAX_UPLOAD_BYTES;
    for input in inputs {
        let data = match input {
            ImageInput::Document { name, data } if valid_upload_name(name) => data.as_ref(),
            ImageInput::Clipboard(mime, url) => url
                .strip_prefix(&format!("data:{mime};base64,"))
                .ok_or_else(invalid)?,
            _ => {
                return Err(io::Error::other(
                    "An uploaded attachment needs a valid file name and device bytes.",
                ));
            }
        };
        left = left
            .checked_sub(upload_bytes(data).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
    }
    let parent = state.join("uploads");
    ox_host_service::private_directory(&parent)?;
    let batch = tempfile::Builder::new()
        .prefix("turn-")
        .tempdir_in(parent.canonicalize()?)?;
    let mut images = Vec::new();
    let mut text = text.clone();
    if !text.trim().is_empty() {
        text.push_str("\n\n");
    }
    text.push_str("Attached files on this host:");
    for (index, input) in inputs.iter().enumerate() {
        if let ImageInput::Document { name, data } = input {
            let bytes = STANDARD
                .decode(data.as_ref())
                .map_err(|_| io::Error::other("Invalid file encoding."))?;
            // Separate directories preserve identical names from different providers.
            let dir = batch.path().join(index.to_string());
            fs::create_dir(&dir)?;
            let path = dir.join(name);
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?
                .write_all(&bytes)?;
            text.push('\n');
            text.push_str(&serde_json::to_string(&path)?);
        } else {
            images.push(input.clone());
        }
    }
    let action = if images.is_empty() {
        Action::SendText(owner.clone(), text)
    } else {
        Action::SendImages(owner.clone(), text, images)
    };
    Ok(Some((action, batch)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn doc(name: &str, data: &str) -> ImageInput {
        ImageInput::Document {
            name: name.to_owned(),
            data: data.into(),
        }
    }

    #[test]
    fn mixed_uploads_preserve_bytes_names_and_native_images() {
        let state = tempfile::tempdir().unwrap();
        let inputs = vec![
            doc("Q4 review.pdf", "AP8="),
            ImageInput::Clipboard("image/png".into(), "data:image/png;base64,AA==".into()),
            doc("Q4 review.pdf", ""),
        ];
        let (action, batch) = stage(
            state.path(),
            &Action::SendImages(Some("session".into()), "Read these".into(), inputs),
        )
        .unwrap()
        .unwrap();
        let Action::SendImages(Some(owner), text, images) = action else {
            panic!("expected mixed attachments")
        };
        assert_eq!(owner, "session");
        assert!(text.starts_with("Read these\n\nAttached files on this host:\n"));
        assert!(matches!(images.as_slice(), [ImageInput::Clipboard(..)]));
        let paths: Vec<PathBuf> = text
            .lines()
            .skip(3)
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(paths.len(), 2);
        for path in &paths {
            assert!(path.starts_with(batch.path()));
            assert_eq!(path.file_name().unwrap(), "Q4 review.pdf");
        }
        assert_eq!(fs::read(&paths[0]).unwrap(), [0, 255]);
        assert!(fs::read(&paths[1]).unwrap().is_empty());
        drop(batch);
        assert!(!paths[0].exists());
    }

    #[test]
    fn document_only_sends_a_regular_prompt_and_invalid_batches_leave_no_files() {
        let state = tempfile::tempdir().unwrap();
        let send = |inputs| {
            stage(
                state.path(),
                &Action::SendImages(None, String::new(), inputs),
            )
        };
        assert!(matches!(
            send(vec![doc("notes.txt", "YQ==")]).unwrap().unwrap().0,
            Action::SendText(None, _)
        ));
        for invalid in [
            doc("../settings", "YQ=="),
            doc("bad.pdf", "AB=="),
            ImageInput::File("/etc/config".into()),
        ] {
            assert!(send(vec![doc("ok.txt", "YQ=="), invalid]).is_err());
        }
        let data = "A".repeat(MAX_UPLOAD_BYTES / 3 * 4);
        assert!(send(vec![doc("large", &data), doc("also", "YQ==")]).is_err());
        assert!(
            send(
                (0..MAX_UPLOAD_FILES)
                    .map(|i| doc(&format!("f{i}.txt"), "YQ=="))
                    .collect()
            )
            .is_ok()
        );
        assert!(
            send(
                (0..=MAX_UPLOAD_FILES)
                    .map(|i| doc(&format!("f{i}.txt"), "YQ=="))
                    .collect()
            )
            .is_err()
        );
        let seven_mib = "A".repeat((7 * 1024 * 1024) / 3 * 4);
        assert!(send(vec![doc("seven.bin", &seven_mib)]).is_ok());
        assert_eq!(
            fs::read_dir(state.path().join("uploads")).unwrap().count(),
            0
        );
    }
}
