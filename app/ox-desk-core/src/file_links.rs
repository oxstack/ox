//! Classification and resolution of Markdown links across all harnesses.
//!
//! Harnesses emit file references in several forms:
//! - bare absolute paths (`/path/to/file.md`),
//! - `file://` URIs (`file:///path/to/file.md#L10-L20`, `file://localhost/...`),
//! - relative paths (`docs/design/routines.md`, `./src/lib.rs:42`),
//! - line/column suffixes (`:42`, `:42:5`, `:42-50`, `#L42`, `#L42-L50`, `#L42C5`),
//! - Markdown heading anchors (`docs/README.md#install`), and
//! - home-relative paths (`~/docs/plan.md`).
use std::path::{Component, Path, PathBuf};

/// One-based line (and optional end line or column) referenced by a file link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,
    pub end: Option<usize>,
    pub column: Option<usize>,
}

impl LineRange {
    /// Human-readable summary of the line reference, such as `line 42` or `lines 10–20`.
    pub fn label(&self) -> String {
        match (self.end, self.column) {
            (Some(end), _) if end > self.start => format!("lines {}–{}", self.start, end),
            (_, Some(col)) => format!("line {}, col {}", self.start, col),
            _ => format!("line {}", self.start),
        }
    }

    /// Whether 1-based line number `line` falls inside this reference.
    pub fn contains(&self, line: usize) -> bool {
        let end = self.end.unwrap_or(self.start).max(self.start);
        line >= self.start && line <= end
    }
}

/// A parsed filesystem link from a Markdown message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    /// Original Markdown destination string before normalization.
    pub raw: String,
    /// Normalized path (resolved against the thread working directory when relative).
    /// Tilde paths (`~/...`) stay unexpanded here until expanded on the owning host.
    pub path: PathBuf,
    /// Literal path before stripping a `:line` suffix, when a suffix was stripped.
    /// Allows checking whether a filename literally ends with `:digits` before falling back.
    pub literal_path: Option<PathBuf>,
    /// Percent-decoded alternative when the raw bare path contained `%XX` escapes.
    pub decoded_path: Option<PathBuf>,
    /// Optional 1-based line range or line+column target.
    pub line: Option<LineRange>,
    /// Optional non-line Markdown heading anchor (without leading `#`).
    pub anchor: Option<String>,
    /// Whether the path started with `~/` (home-relative on the owning host).
    pub tilde: bool,
}

impl FileLink {
    /// Construct a file link for an already-known filesystem path without
    /// re-parsing fragments, `:line` suffixes, or percent-escapes.
    pub fn from_exact_path(path: PathBuf) -> Self {
        let raw = path.display().to_string();
        Self {
            raw,
            path,
            literal_path: None,
            decoded_path: None,
            line: None,
            anchor: None,
            tilde: false,
        }
    }

    /// Display filename (or full path if there is no final component).
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.path.display().to_string())
    }

    /// Optional suffix describing the targeted line range or anchor.
    pub fn location_label(&self) -> Option<String> {
        if let Some(line) = &self.line {
            Some(line.label())
        } else {
            self.anchor.as_ref().map(|anchor| format!("#{anchor}"))
        }
    }

    /// Expand a leading `~/` against `home`, leaving all other paths unchanged.
    pub fn expand_tilde(&self, home: Option<&Path>) -> PathBuf {
        if self.tilde
            && let Some(home) = home
            && let Ok(rest) = self.path.strip_prefix("~")
        {
            return normalize_lexical(&home.join(rest));
        }
        self.path.clone()
    }

    /// Candidate paths to probe on the local filesystem, in preference order:
    /// 1. literal path before stripping `:line` (in case a filename contains `:digits`),
    /// 2. normalized path (with `~/` expanded when `home` is provided),
    /// 3. percent-decoded path (when a bare Markdown link encoded spaces as `%20`).
    pub fn local_candidates(&self, home: Option<&Path>) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(3);
        let expand = |p: &Path| {
            if self.tilde
                && let Some(home) = home
                && let Ok(rest) = p.strip_prefix("~")
            {
                normalize_lexical(&home.join(rest))
            } else {
                p.to_path_buf()
            }
        };
        if let Some(literal) = &self.literal_path {
            out.push(expand(literal));
        }
        let primary = expand(&self.path);
        if !out.contains(&primary) {
            out.push(primary);
        }
        if let Some(decoded) = &self.decoded_path {
            let decoded = expand(decoded);
            if !out.contains(&decoded) {
                out.push(decoded);
            }
        }
        out
    }

    /// Best path to copy or send to a remote host (with location preserved only in UI labels).
    pub fn copy_path(&self) -> String {
        self.path.display().to_string()
    }
}

/// Classification of a Markdown link destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// Web or external application URL (`https://`, `http://`, `mailto:`, `tel:`, etc.).
    External(String),
    /// Filesystem link pointing to a file or directory on the owning host.
    File(FileLink),
    /// Same-document heading fragment (`#section`).
    Fragment(String),
    /// Empty, unsafe (`javascript:`, `data:`, `vbscript:`), or non-local `file://host/...`.
    Unsupported,
}

/// Classify a Markdown link destination `href` relative to the thread's working directory `cwd`.
pub fn classify(href: &str, cwd: &Path) -> LinkTarget {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return LinkTarget::Unsupported;
    }
    if let Some(fragment) = trimmed.strip_prefix('#') {
        return LinkTarget::Fragment(fragment.to_owned());
    }

    // Check URI schemes first.
    if let Some((scheme, rest)) = split_scheme(trimmed) {
        let lower = scheme.to_ascii_lowercase();
        match lower.as_str() {
            "http" | "https" => {
                if rest.starts_with("//") {
                    return LinkTarget::External(trimmed.to_owned());
                }
                return LinkTarget::Unsupported;
            }
            "mailto" | "tel" | "sms" => return LinkTarget::External(trimmed.to_owned()),
            "javascript" | "data" | "vbscript" | "blob" => return LinkTarget::Unsupported,
            "file" => return parse_file_uri(trimmed, rest),
            _ if rest.starts_with("//") => {
                // Other explicit app URIs such as `vscode://`, `cursor://`, `zed://`.
                // Reject `conversation://` internal links which have no OS handler.
                if lower == "conversation" {
                    return LinkTarget::Unsupported;
                }
                return LinkTarget::External(trimmed.to_owned());
            }
            _ => {
                // Fall through: strings like `README.md:42` or `Makefile:10:5` look like
                // `scheme:digits` under RFC 3986 because `.` is valid in URI schemes.
                if !looks_like_line_suffix(rest) {
                    return LinkTarget::Unsupported;
                }
            }
        }
    }

    parse_bare_path(trimmed, cwd)
}

fn split_scheme(value: &str) -> Option<(&str, &str)> {
    let colon = value.find(':')?;
    let scheme = &value[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme, &value[colon + 1..]))
}

fn looks_like_line_suffix(rest: &str) -> bool {
    parse_colon_location(rest).is_some()
}

fn parse_file_uri(raw: &str, rest: &str) -> LinkTarget {
    // Strip fragment and query before decoding path.
    let (without_fragment, fragment) = split_fragment(rest);
    let without_query = without_fragment
        .split_once('?')
        .map_or(without_fragment, |(p, _)| p);

    let encoded_path = if let Some(after_slashes) = without_query.strip_prefix("//") {
        if after_slashes.starts_with('/') {
            // `file:///abs/path`
            after_slashes
        } else if after_slashes
            .strip_prefix("localhost/")
            .or_else(|| after_slashes.strip_prefix("LOCALHOST/"))
            .is_some()
        {
            // Keep leading slash by slicing from right after `localhost`.
            &after_slashes["localhost".len()..]
        } else {
            // Non-local authority like `file://other-host/path` is not a local path.
            return LinkTarget::Unsupported;
        }
    } else if without_query.starts_with('/') {
        // Lenient `file:/abs/path`
        without_query
    } else {
        return LinkTarget::Unsupported;
    };

    let Some(decoded) = percent_decode_utf8(encoded_path) else {
        return LinkTarget::Unsupported;
    };
    if decoded.is_empty() || decoded.contains('\0') {
        return LinkTarget::Unsupported;
    }

    let (line_from_frag, anchor) = parse_fragment(fragment);
    let (path_str, literal_str, line_from_colon) = if line_from_frag.is_none() {
        strip_colon_location(&decoded)
    } else {
        (decoded.as_str(), None, None)
    };

    let path = normalize_lexical(Path::new(path_str));
    let literal_path = literal_str.map(|s| normalize_lexical(Path::new(s)));
    LinkTarget::File(FileLink {
        raw: raw.to_owned(),
        path,
        literal_path,
        decoded_path: None,
        line: line_from_frag.or(line_from_colon),
        anchor,
        tilde: false,
    })
}

fn parse_bare_path(raw: &str, cwd: &Path) -> LinkTarget {
    if raw.contains('\0') {
        return LinkTarget::Unsupported;
    }
    let (without_fragment, fragment) = split_fragment(raw);
    let without_fragment = without_fragment.trim();
    if without_fragment.is_empty() {
        return LinkTarget::Unsupported;
    }

    let (line_from_frag, anchor) = parse_fragment(fragment);
    let (path_str, literal_str, line_from_colon) = if line_from_frag.is_none() {
        strip_colon_location(without_fragment)
    } else {
        (without_fragment, None, None)
    };

    if path_str.is_empty() {
        return LinkTarget::Unsupported;
    }

    let tilde = path_str == "~" || path_str.starts_with("~/");
    let resolve = |candidate: &str| -> PathBuf {
        let p = Path::new(candidate);
        if tilde || p.is_absolute() {
            normalize_lexical(p)
        } else {
            normalize_lexical(&cwd.join(p))
        }
    };

    let path = resolve(path_str);
    let literal_path = literal_str.map(&resolve);
    let decoded_path = if path_str.contains('%') {
        percent_decode_utf8(path_str)
            .filter(|decoded| decoded != path_str && !decoded.contains('\0'))
            .map(|decoded| resolve(&decoded))
    } else {
        None
    };

    LinkTarget::File(FileLink {
        raw: raw.to_owned(),
        path,
        literal_path,
        decoded_path,
        line: line_from_frag.or(line_from_colon),
        anchor,
        tilde,
    })
}

fn split_fragment(value: &str) -> (&str, Option<&str>) {
    match value.split_once('#') {
        Some((before, after)) if !after.is_empty() => (before, Some(after)),
        Some((before, _)) => (before, None),
        None => (value, None),
    }
}

fn parse_fragment(fragment: Option<&str>) -> (Option<LineRange>, Option<String>) {
    let Some(fragment) = fragment.map(str::trim).filter(|f| !f.is_empty()) else {
        return (None, None);
    };
    if let Some(range) = parse_hash_location(fragment) {
        return (Some(range), None);
    }
    (None, Some(fragment.to_owned()))
}

/// Parses GitHub/IDE/Antigravity hash line anchors:
/// `L42`, `L42-L50`, `L42-50`, `L42C5`, `L42C5-L50C12`, `l42`, `42`, `42-50`.
fn parse_hash_location(fragment: &str) -> Option<LineRange> {
    let parse_point = |part: &str, require_prefix: bool| -> Option<(usize, Option<usize>)> {
        let body = if let Some(rest) = part.strip_prefix(['L', 'l']) {
            rest
        } else if require_prefix {
            return None;
        } else {
            part
        };
        if let Some((line_str, col_str)) = body.split_once(['C', 'c']) {
            let line = parse_positive_usize(line_str)?;
            let col = parse_positive_usize(col_str)?;
            Some((line, Some(col)))
        } else {
            Some((parse_positive_usize(body)?, None))
        }
    };

    if let Some((left, right)) = fragment.split_once('-') {
        let (start, col) = parse_point(left, false)?;
        let (end, _) = parse_point(right, false)?;
        if end < start {
            return None;
        }
        Some(LineRange {
            start,
            end: Some(end),
            column: col,
        })
    } else {
        let (start, col) = parse_point(fragment, false)?;
        Some(LineRange {
            start,
            end: None,
            column: col,
        })
    }
}

/// Strips a trailing `:line`, `:line:col`, `:line-end`, or `:line:col-end:col` suffix.
fn strip_colon_location(path: &str) -> (&str, Option<&str>, Option<LineRange>) {
    // Only consider colons after the final `/`.
    let base_start = path.rfind('/').map_or(0, |i| i + 1);
    let tail = &path[base_start..];

    // Find the first `:` in the filename whose remainder parses as a line location.
    for (rel_idx, _) in tail.match_indices(':') {
        let split = base_start + rel_idx;
        if split == 0 || split == base_start {
            continue;
        }
        let suffix = &path[split + 1..];
        if let Some(range) = parse_colon_location(suffix) {
            return (&path[..split], Some(path), Some(range));
        }
    }
    (path, None, None)
}

/// Parses `:42`, `:42:5`, `:42-50`, `:42:5-50:12`, `:42:5-12` (the part after the first `:`).
fn parse_colon_location(suffix: &str) -> Option<LineRange> {
    if suffix.is_empty() {
        return None;
    }
    if let Some((left, right)) = suffix.split_once('-') {
        let (start, col) = parse_line_col(left)?;
        let end = if let Some((end_line, _end_col)) = right.split_once(':') {
            parse_positive_usize(end_line)?
        } else if col.is_some() {
            // `42:5-12` is a column range on line 42; keep start = 42.
            let _end_col = parse_positive_usize(right)?;
            start
        } else {
            parse_positive_usize(right)?
        };
        if end < start {
            return None;
        }
        return Some(LineRange {
            start,
            end: (end > start).then_some(end),
            column: col,
        });
    }
    let (start, col) = parse_line_col(suffix)?;
    Some(LineRange {
        start,
        end: None,
        column: col,
    })
}

fn parse_line_col(part: &str) -> Option<(usize, Option<usize>)> {
    if let Some((line_str, col_str)) = part.split_once(':') {
        Some((
            parse_positive_usize(line_str)?,
            Some(parse_positive_usize(col_str)?),
        ))
    } else {
        Some((parse_positive_usize(part)?, None))
    }
}

fn parse_positive_usize(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: usize = text.parse().ok()?;
    (value > 0).then_some(value)
}

/// Whether a path has a Markdown file extension (`.md`, `.markdown`, `.mdx`).
pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md")
                || ext.eq_ignore_ascii_case("markdown")
                || ext.eq_ignore_ascii_case("mdx")
        })
}

/// Remove redundant `.` components while preserving `..` so symlinked parent
/// segments resolve accurately on the owning host's filesystem.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Decode `%XX` sequences into UTF-8. Returns `None` if an escape is malformed or non-UTF-8.
pub fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_value(bytes[i + 1])?;
            let lo = hex_value(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Compute a 0-based inclusive-start / exclusive-end line window for previewing text
/// when a link targets an optional line range.
pub fn preview_window(
    total_lines: usize,
    target: Option<&LineRange>,
    page_lines: usize,
) -> (usize, usize) {
    if total_lines == 0 || page_lines == 0 {
        return (0, 0);
    }
    let Some(target) = target else {
        return (0, total_lines.min(page_lines));
    };
    let zero_based = target
        .start
        .saturating_sub(1)
        .min(total_lines.saturating_sub(1));
    let context_before = (page_lines / 4).min(8);
    let start = zero_based.saturating_sub(context_before);
    let end = (start + page_lines).min(total_lines);
    let start = end.saturating_sub(page_lines);
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> PathBuf {
        PathBuf::from("/home/user/work/ox-wt")
    }

    #[test]
    fn classifies_absolute_worktree_markdown_path() {
        let target = classify("/home/user/work/ox-wt/docs/design/routines.md", &cwd());
        let LinkTarget::File(file) = target else {
            panic!("expected file link, got {target:?}");
        };
        assert_eq!(
            file.path,
            PathBuf::from("/home/user/work/ox-wt/docs/design/routines.md")
        );
        assert_eq!(file.line, None);
        assert_eq!(file.anchor, None);
        assert_eq!(file.file_name(), "routines.md");
    }

    #[test]
    fn classifies_antigravity_file_uri_with_line_range_and_spaces() {
        let target = classify(
            "file:///home/user/work/ox-wt/docs/my%20notes.md#L10-L20",
            &cwd(),
        );
        let LinkTarget::File(file) = target else {
            panic!("expected file link, got {target:?}");
        };
        assert_eq!(
            file.path,
            PathBuf::from("/home/user/work/ox-wt/docs/my notes.md")
        );
        assert_eq!(
            file.line,
            Some(LineRange {
                start: 10,
                end: Some(20),
                column: None,
            })
        );
        assert_eq!(file.location_label().as_deref(), Some("lines 10–20"));
    }

    #[test]
    fn classifies_file_localhost_uri() {
        let target = classify("file://localhost/tmp/plan.md#L7", &cwd());
        let LinkTarget::File(file) = target else {
            panic!("expected file link, got {target:?}");
        };
        assert_eq!(file.path, PathBuf::from("/tmp/plan.md"));
        assert_eq!(
            file.line,
            Some(LineRange {
                start: 7,
                end: None,
                column: None,
            })
        );
    }

    #[test]
    fn rejects_non_local_file_uri_authority() {
        assert_eq!(
            classify("file://other-machine/etc/hosts", &cwd()),
            LinkTarget::Unsupported
        );
    }

    #[test]
    fn classifies_codex_and_claude_colon_line_and_column_links() {
        let target = classify("/home/user/work/ox-wt/src/main.rs:126:5", &cwd());
        let LinkTarget::File(file) = target else {
            panic!("expected file link, got {target:?}");
        };
        assert_eq!(
            file.path,
            PathBuf::from("/home/user/work/ox-wt/src/main.rs")
        );
        assert_eq!(
            file.literal_path,
            Some(PathBuf::from("/home/user/work/ox-wt/src/main.rs:126:5"))
        );
        assert_eq!(
            file.line,
            Some(LineRange {
                start: 126,
                end: None,
                column: Some(5),
            })
        );
        assert_eq!(file.location_label().as_deref(), Some("line 126, col 5"));
    }

    #[test]
    fn classifies_relative_paths_including_dot_and_colon_line() {
        let target = classify("README.md:42", &cwd());
        let LinkTarget::File(file) = target else {
            panic!("expected file link, got {target:?}");
        };
        assert_eq!(file.path, PathBuf::from("/home/user/work/ox-wt/README.md"));
        assert_eq!(
            file.line,
            Some(LineRange {
                start: 42,
                end: None,
                column: None,
            })
        );

        let rel = classify("./docs/design/routines.md#overview", &cwd());
        let LinkTarget::File(file) = rel else {
            panic!("expected file link, got {rel:?}");
        };
        assert_eq!(
            file.path,
            PathBuf::from("/home/user/work/ox-wt/docs/design/routines.md")
        );
        assert_eq!(file.anchor.as_deref(), Some("overview"));
        assert_eq!(file.location_label().as_deref(), Some("#overview"));
        assert!(is_markdown_path(&file.path));

        // Preserve `..` segments until filesystem resolution so symlinks work accurately.
        let parent_ref = classify("current/../README.md", &cwd());
        let LinkTarget::File(parent_file) = parent_ref else {
            panic!("expected file link, got {parent_ref:?}");
        };
        assert_eq!(
            parent_file.path,
            PathBuf::from("/home/user/work/ox-wt/current/../README.md")
        );
    }

    #[test]
    fn classifies_tilde_and_percent_encoded_bare_paths() {
        let tilde = classify("~/docs/plan.md#L5", &cwd());
        let LinkTarget::File(file) = tilde else {
            panic!("expected file link, got {tilde:?}");
        };
        assert!(file.tilde);
        assert_eq!(
            file.expand_tilde(Some(Path::new("/home/user"))),
            PathBuf::from("/home/user/docs/plan.md")
        );

        let spaced = classify("/home/user/my%20file.md", &cwd());
        let LinkTarget::File(file) = spaced else {
            panic!("expected file link, got {spaced:?}");
        };
        assert_eq!(file.path, PathBuf::from("/home/user/my%20file.md"));
        assert_eq!(
            file.decoded_path,
            Some(PathBuf::from("/home/user/my file.md"))
        );
    }

    #[test]
    fn preserves_external_urls_and_blocks_unsafe_schemes() {
        assert_eq!(
            classify("https://github.com/oxstack/ox/issues/483", &cwd()),
            LinkTarget::External("https://github.com/oxstack/ox/issues/483".into())
        );
        assert_eq!(
            classify("mailto:dev@example.com", &cwd()),
            LinkTarget::External("mailto:dev@example.com".into())
        );
        assert_eq!(
            classify("#heading", &cwd()),
            LinkTarget::Fragment("heading".into())
        );
        assert_eq!(
            classify("javascript:alert(1)", &cwd()),
            LinkTarget::Unsupported
        );
        assert_eq!(
            classify("data:text/plain,hi", &cwd()),
            LinkTarget::Unsupported
        );
        assert_eq!(
            classify("conversation://abc-123", &cwd()),
            LinkTarget::Unsupported
        );
    }

    #[test]
    fn preview_window_centers_around_targeted_line() {
        assert_eq!(preview_window(200, None, 80), (0, 80));
        let line = LineRange {
            start: 120,
            end: Some(125),
            column: None,
        };
        let (start, end) = preview_window(200, Some(&line), 80);
        assert!(start <= 119 && end >= 125);
        assert_eq!(end - start, 80);
    }
}
