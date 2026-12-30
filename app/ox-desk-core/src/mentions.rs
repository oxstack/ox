//! File search is scoped to the selected worktree. Clipboard images own their bytes
//! until the same thread’s turn or steer has been accepted.
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read as _},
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
const MAX_LOCAL_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

impl ImageInput {
    /// Decode a clipboard data URL or read a local image file into `(mime_type, base64_data)`.
    pub fn read_base64(&self) -> io::Result<(String, String)> {
        match self {
            Self::Clipboard(mime, url) => {
                let data = url
                    .strip_prefix(&format!("data:{mime};base64,"))
                    .filter(|data| !data.is_empty() && mime.starts_with("image/"))
                    .ok_or_else(|| io::Error::other("Could not read the attached image."))?;
                Ok((mime.clone(), data.to_owned()))
            }
            Self::File(path) => {
                let file = File::open(path).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("Could not read attached image {}: {error}", path.display()),
                    )
                })?;
                let mut bytes = Vec::new();
                file.take(MAX_LOCAL_IMAGE_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.is_empty() {
                    return Err(io::Error::other("Attached image file is empty."));
                }
                if bytes.len() as u64 > MAX_LOCAL_IMAGE_BYTES {
                    return Err(io::Error::other("Attached image exceeds the 20 MiB limit."));
                }
                let mime = detect_image_mime(&bytes, path).ok_or_else(|| {
                    io::Error::other(format!(
                        "Unsupported image format for {}. Use PNG, JPEG, GIF, or WebP.",
                        path.display()
                    ))
                })?;
                Ok((mime.to_owned(), encode_base64(&bytes)))
            }
            Self::Document { .. } => Err(io::Error::other(
                "Upload files through the OX session host.",
            )),
        }
    }
}

fn detect_image_mime(bytes: &[u8], path: &Path) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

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
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComposerContext {
    DiffRange {
        path: String,
        start_line: usize,
        end_line: usize,
        excerpt: String,
        #[serde(default)]
        note: Option<String>,
    },
    FileRange {
        path: String,
        start_line: usize,
        end_line: usize,
        excerpt: String,
        #[serde(default)]
        note: Option<String>,
    },
    TerminalExcerpt {
        #[serde(default)]
        command: Option<String>,
        excerpt: String,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    MessageQuote {
        role: String,
        excerpt: String,
    },
    WorkerResult {
        job_id: String,
        label: String,
        summary: String,
    },
}

impl ComposerContext {
    pub fn label(&self) -> String {
        match self {
            Self::DiffRange {
                path,
                start_line,
                end_line,
                ..
            } => format!("Diff · {path}:{start_line}-{end_line}"),
            Self::FileRange {
                path,
                start_line,
                end_line,
                ..
            } => format!("File · {path}:{start_line}-{end_line}"),
            Self::TerminalExcerpt {
                command, exit_code, ..
            } => format!(
                "Terminal{}{}",
                command
                    .as_ref()
                    .map_or(String::new(), |c| format!(" · {c}")),
                exit_code.map_or(String::new(), |n| format!(" (exit {n})"))
            ),
            Self::MessageQuote { role, .. } => format!("Quote · {role}"),
            Self::WorkerResult { job_id, label, .. } => format!("Worker · {label} ({job_id})"),
        }
        .replace(['\n', '\r'], " ")
    }
    pub fn excerpt(&self) -> &str {
        match self {
            Self::DiffRange { excerpt, .. }
            | Self::FileRange { excerpt, .. }
            | Self::TerminalExcerpt { excerpt, .. }
            | Self::MessageQuote { excerpt, .. } => excerpt,
            Self::WorkerResult { summary, .. } => summary,
        }
    }
    pub fn note_mut(&mut self) -> Option<&mut Option<String>> {
        match self {
            Self::DiffRange { note, .. } | Self::FileRange { note, .. } => Some(note),
            _ => None,
        }
    }
}

pub fn attributed(text: &str, contexts: &[ComposerContext]) -> String {
    let mut out = text.to_owned();
    for context in contexts {
        let body = context.excerpt();
        let fence = "`".repeat(
            3.max(
                body.split(|c| c != '`')
                    .map(str::len)
                    .max()
                    .unwrap_or_default()
                    + 1,
            ),
        );
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let language = if matches!(context, ComposerContext::DiffRange { .. }) {
            "diff"
        } else {
            ""
        };
        out.push_str(&format!(
            "### {}\n\n{fence}{language}\n{body}",
            context.label()
        ));
        if !body.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&fence);
        if let ComposerContext::DiffRange {
            note: Some(note), ..
        }
        | ComposerContext::FileRange {
            note: Some(note), ..
        } = context
        {
            out.push_str("\n\nNote: ");
            out.push_str(note);
        }
    }
    out
}

#[derive(Default, Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    pub contexts: Vec<ComposerContext>,
    pub attachments: Vec<ImageInput>,
    pub created_at: u64,
}
impl QueuedPrompt {
    pub fn preview(&self) -> String {
        self.text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.chars().take(100).collect())
            .or_else(|| self.contexts.first().map(ComposerContext::label))
            .or_else(|| self.attachments.first().map(ImageInput::label))
            .unwrap_or_default()
    }
    pub fn send(&self, thread: String) -> crate::actions::Action {
        let text = attributed(&self.text, &self.contexts);
        if self.attachments.is_empty() {
            crate::actions::Action::SendText(Some(thread), text)
        } else {
            crate::actions::Action::SendImages(Some(thread), text, self.attachments.clone())
        }
    }
}

pub fn pasted_document(text: &str) -> Option<ImageInput> {
    use base64::Engine as _;
    (text.len() >= 32 * 1024).then(|| ImageInput::Document {
        name: format!("Pasted text ({} KB).txt", text.len().div_ceil(1024)),
        data: base64::engine::general_purpose::STANDARD
            .encode(text)
            .into(),
    })
}
#[test]
fn context_fences_and_paste_boundaries() {
    let c: ComposerContext =
        serde_json::from_value(serde_json::json!({"kind":"terminal_excerpt","excerpt":"```"}))
            .unwrap();
    assert_eq!(
        attributed("check", &[c]),
        "check\n\n### Terminal\n\n````\n```\n````"
    );
    assert!(pasted_document(&"a".repeat(32767)).is_none());
    assert!(pasted_document(&"é".repeat(16384)).is_some());
}

/// Kept separately from plain drafts and pending sends so older clients can
/// still read and update their files without discarding the stash.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct PromptStash {
    identity: String,
    scopes: Vec<(crate::host_protocol::Scope, StashEntries)>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct StashEntries(Vec<(Option<String>, Vec<Stashed>)>);
#[derive(serde::Serialize, serde::Deserialize)]
struct Stashed {
    text: String,
    #[serde(default)]
    contexts: Vec<ComposerContext>,
    #[serde(default)]
    attachments: Vec<ImageInput>,
}
impl PromptStash {
    pub fn set_identity(&mut self, identity: &str) {
        self.identity = identity.to_owned();
    }
    pub fn load(path: &Path, identity: &str) -> io::Result<Self> {
        let file = match File::open(path) {
            Ok(f) => Some(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(file) = file {
            let saved: Self = serde_json::from_reader(io::BufReader::new(file))?;
            if saved.identity == identity {
                return Ok(saved);
            }
        }
        Ok(Self {
            identity: identity.into(),
            ..Default::default()
        })
    }
    pub fn replace(&mut self, scope: &crate::host_protocol::Scope, entries: StashEntries) {
        self.scopes.retain(|(s, _)| s != scope);
        if !entries.0.is_empty() {
            self.scopes.push((scope.clone(), entries));
        }
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if self.scopes.is_empty() && self.extra.is_empty() {
            return crate::conversation_drafts::remove(path);
        }
        crate::state_file::write_json(path, self)
    }
    pub fn restore(self, scope: &crate::host_protocol::Scope, store: &mut crate::store::Store) {
        if let Some((_, entries)) = self.scopes.into_iter().find(|(s, _)| s == scope) {
            for (owner, stack) in entries.0 {
                for saved in stack {
                    store.restore_stashed(
                        owner.clone(),
                        saved.text,
                        saved.contexts,
                        saved.attachments,
                    );
                }
            }
        }
    }
}
impl StashEntries {
    pub(crate) fn push(
        &mut self,
        owner: Option<String>,
        drafts: impl Iterator<Item = (String, Vec<ComposerContext>, Vec<ImageInput>)>,
    ) {
        let stack: Vec<_> = drafts
            .map(|(text, contexts, attachments)| Stashed {
                text,
                contexts,
                attachments,
            })
            .collect();
        if !stack.is_empty() {
            self.0.push((owner, stack));
        }
    }
}

#[derive(Clone)]
pub enum ComposerTool {
    Stash,
    ShowStash,
    Restore(usize),
    Clear,
    Preview(usize),
    Note(usize),
    Remove(usize),
    Edit(String),
    Save(String),
    Queue(Box<crate::actions::Action>),
}
pub struct ToolRow {
    pub expanded: bool,
    pub preview: Option<String>,
    pub actions: Vec<(String, ComposerTool)>,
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

    #[test]
    fn read_base64_encodes_local_files_and_clipboard_images() {
        let clip =
            ImageInput::Clipboard("image/png".into(), Arc::from("data:image/png;base64,AQID"));
        assert_eq!(
            clip.read_base64().unwrap(),
            ("image/png".into(), "AQID".into())
        );

        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("shot.png");
        let png_bytes = b"\x89PNG\r\n\x1a\nabc";
        std::fs::write(&png_path, png_bytes).unwrap();
        let (mime, encoded) = ImageInput::File(png_path).read_base64().unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(encoded, "iVBORw0KGgphYmM=");

        let txt_path = dir.path().join("notes.txt");
        std::fs::write(&txt_path, b"not an image").unwrap();
        assert!(ImageInput::File(txt_path).read_base64().is_err());
    }
}
