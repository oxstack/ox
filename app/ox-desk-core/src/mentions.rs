//! File search is scoped to the selected worktree. Clipboard images own their bytes
//! until the same thread’s turn or steer has been accepted.
use serde::Deserialize;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

pub fn token(text: &str, caret: usize) -> Option<Range<usize>> {
    let before = text.get(..caret)?;
    let start = before
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + before[i..].chars().next().unwrap().len_utf8());
    before[start..].strip_prefix('@')?;
    let end = text[caret..]
        .find(char::is_whitespace)
        .map_or(text.len(), |n| caret + n);
    Some(start..end)
}
/// The composer text for one file row: `@path`, quoted when the path contains
/// whitespace the way the desktop composer inserts it. The host projects the
/// path relative to the project, so this never names a file outside it.
pub fn tag(path: &str) -> String {
    if path.chars().any(char::is_whitespace) {
        format!("@{}", serde_json::json!(path))
    } else {
        format!("@{path}")
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct FileMatch {
    pub root: PathBuf,
    pub path: PathBuf,
    pub match_type: String,
}
#[derive(Debug, Deserialize)]
pub struct Matches {
    pub files: Vec<FileMatch>,
}
impl FileMatch {
    pub fn in_project(&self, project: &Path) -> Option<&Path> {
        if self.root != project || self.match_type != "file" {
            return None;
        }
        let relative = if self.path.is_absolute() {
            self.path.strip_prefix(project).ok()?
        } else {
            self.path.as_path()
        };
        relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
            .then_some(relative)
    }
}
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImageInput {
    File(PathBuf),
    Clipboard(String, Arc<str>),
    /// A file picked on a paired device. Only the host assigns its storage path.
    Document {
        name: String,
        data: Arc<str>,
    },
}
impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label())
    }
}
impl ImageInput {
    pub fn label(&self) -> String {
        match self {
            Self::Document { name, .. } => name.clone(),
            Self::File(p) => p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            Self::Clipboard(mime, _) => format!(
                "Pasted {}",
                mime.trim_start_matches("image/").to_uppercase()
            ),
        }
    }
}

// Keep uploaded bytes shared with the draft until the Codex pipe writer serializes them.
#[derive(serde::Serialize)]
#[serde(tag = "type")]
pub enum TurnInput {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "localImage")]
    LocalImage { path: PathBuf },
    #[serde(rename = "image")]
    Image { url: Arc<str> },
}

/// The basename comes from a picker on another device and must stay a single file.
pub fn valid_upload_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

pub const MAX_UPLOAD_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_UPLOAD_FILES: usize = 10;

/// Size of canonical padded base64. The host decodes the document before publishing it.
pub fn upload_bytes(data: &str) -> Option<usize> {
    if data.len() > MAX_UPLOAD_BYTES.div_ceil(3) * 4 || !data.len().is_multiple_of(4) {
        return None;
    }
    let content = data.trim_end_matches('=');
    let padding = data.len() - content.len();
    (padding <= 2
        && content
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')))
    .then(|| data.len() / 4 * 3 - padding)
}

pub fn turn_input(text: String, images: &[ImageInput]) -> std::io::Result<Vec<TurnInput>> {
    let mut input = Vec::with_capacity(images.len() + 1);
    if !text.is_empty() {
        input.push(TurnInput::Text { text });
    }
    for image in images {
        input.push(match image {
            ImageInput::File(path) => TurnInput::LocalImage { path: path.clone() },
            ImageInput::Clipboard(_, url) => TurnInput::Image { url: url.clone() },
            ImageInput::Document { .. } => {
                return Err(std::io::Error::other(
                    "Upload files through the OX session host.",
                ));
            }
        });
    }
    Ok(input)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mention_uses_byte_offsets_and_ignores_email() {
        assert_eq!(token("hi 🌱 @src and", 11), Some(8..12));
        assert_eq!(token("a@b", 3), None);
    }
    #[test]
    fn tags_quote_only_paths_with_whitespace() {
        assert_eq!(tag("src/lib.rs"), "@src/lib.rs");
        assert_eq!(tag("my docs/a b.pdf"), "@\"my docs/a b.pdf\"");
    }
    #[test]
    fn mixed_input_retains_native_image_types() {
        let v = turn_input(
            "look".into(),
            &[
                ImageInput::File("/a/b.png".into()),
                ImageInput::Clipboard("image/png".into(), Arc::from("data:image/png;base64,AQID")),
            ],
        )
        .unwrap();
        let v = serde_json::to_value(v).unwrap();
        assert_eq!(v[0]["text"], "look");
        assert_eq!(v[1]["type"], "localImage");
        assert_eq!(v[2]["url"], "data:image/png;base64,AQID");
    }
}
