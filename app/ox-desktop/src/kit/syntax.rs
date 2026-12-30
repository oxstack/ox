//! Bounded O(visible page) syntax highlighting for Desktop diff and file preview panes.
//!
//! Uses `gpui_component::highlighter::SyntaxHighlighter` for the locked `tree-sitter`
//! grammars (`rust`, `python`, `bash`, `json`) and `ox_desk_core::syntax` for other
//! common workspace languages, with a 24-entry page cache so GPUI redraw frames never
//! re-run tree-sitter on unchanged visible slices.
use crate::appearance::{Palette, mix};
use gpui::{App, FontStyle, FontWeight, HighlightStyle, rgb};
use gpui_component::{ActiveTheme, Rope, highlighter::SyntaxHighlighter};
use ox_desk_core::syntax::{
    LexLanguage, MAX_HIGHLIGHT_LINE_BYTES, SyntaxBackend, TokenKind, classify_path, tokenize_lines,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    hash::{Hash, Hasher},
    ops::Range,
};

const CACHE_CAPACITY: usize = 24;

#[derive(Clone, Eq, PartialEq)]
struct CacheKey {
    path: String,
    bg: u32,
    fg: u32,
    diff_mode: bool,
    digest: u64,
}

type LineHighlights = Vec<(Range<usize>, HighlightStyle)>;

thread_local! {
    static PAGE_CACHE: RefCell<VecDeque<(CacheKey, Vec<LineHighlights>)>> =
        RefCell::new(VecDeque::with_capacity(CACHE_CAPACITY));
}

fn hash_lines(lines: &[&str]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    lines.len().hash(&mut hasher);
    for line in lines {
        line.hash(&mut hasher);
    }
    hasher.finish()
}

/// Compute syntax highlights for a visible page of source file lines (`O(lines.len())`).
pub(crate) fn highlight_code_lines(
    path: &str,
    lines: &[&str],
    p: Palette,
    cx: &App,
) -> Vec<LineHighlights> {
    if lines.is_empty() {
        return Vec::new();
    }
    let backend = classify_path(path);
    if backend == SyntaxBackend::Plain {
        return vec![Vec::new(); lines.len()];
    }
    let key = CacheKey {
        path: path.to_owned(),
        bg: p.bg,
        fg: p.fg,
        diff_mode: false,
        digest: hash_lines(lines),
    };
    if let Some(hit) = PAGE_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| v.clone())
    }) {
        return hit;
    }
    let computed = match backend {
        SyntaxBackend::TreeSitter(lang) => run_tree_sitter(lang, lines, cx),
        SyntaxBackend::Lexical(lang) => run_lexical(lang, lines, p),
        SyntaxBackend::Plain => vec![Vec::new(); lines.len()],
    };
    store_cache(key, computed.clone());
    computed
}

/// Compute syntax highlights for a visible page of unified/split diff lines (`+`, `-`, `' '`),
/// coloring the leading diff sign semantically while syntax-highlighting the code body.
pub(crate) fn highlight_diff_lines(
    path: &str,
    lines: &[&str],
    p: Palette,
    cx: &App,
) -> Vec<LineHighlights> {
    if lines.is_empty() {
        return Vec::new();
    }
    let key = CacheKey {
        path: path.to_owned(),
        bg: p.bg,
        fg: p.fg,
        diff_mode: true,
        digest: hash_lines(lines),
    };
    if let Some(hit) = PAGE_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| v.clone())
    }) {
        return hit;
    }

    let backend = classify_path(path);
    let mut stripped: Vec<&str> = Vec::with_capacity(lines.len());
    let mut is_code_row: Vec<bool> = Vec::with_capacity(lines.len());
    for &line in lines {
        if is_diff_metadata_line(line) {
            stripped.push("");
            is_code_row.push(false);
        } else if let Some(rest) = line
            .strip_prefix('+')
            .or_else(|| line.strip_prefix('-'))
            .or_else(|| line.strip_prefix(' '))
        {
            stripped.push(rest);
            is_code_row.push(true);
        } else {
            stripped.push(line);
            is_code_row.push(false);
        }
    }

    let mut body_spans = match backend {
        SyntaxBackend::TreeSitter(lang) => run_tree_sitter(lang, &stripped, cx),
        SyntaxBackend::Lexical(lang) => run_lexical(lang, &stripped, p),
        SyntaxBackend::Plain => vec![Vec::new(); lines.len()],
    };

    let mut out = Vec::with_capacity(lines.len());
    for (idx, &line) in lines.iter().enumerate() {
        let mut row_spans = Vec::new();
        if is_code_row[idx] {
            if line.starts_with('+') {
                row_spans.push((
                    0..1,
                    HighlightStyle {
                        color: Some(rgb(p.success).into()),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                ));
            } else if line.starts_with('-') {
                row_spans.push((
                    0..1,
                    HighlightStyle {
                        color: Some(rgb(p.error).into()),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                ));
            }
            for (range, style) in std::mem::take(&mut body_spans[idx]) {
                let start = (range.start + 1).min(line.len());
                let end = (range.end + 1).min(line.len());
                if start < end && line.is_char_boundary(start) && line.is_char_boundary(end) {
                    row_spans.push((start..end, style));
                }
            }
        }
        out.push(row_spans);
    }

    store_cache(key, out.clone());
    out
}

fn is_diff_metadata_line(line: &str) -> bool {
    line.starts_with("@@")
        || line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("new file mode ")
        || line.starts_with("deleted file mode ")
        || line.starts_with("similarity index ")
        || line.starts_with("rename from ")
        || line.starts_with("rename to ")
        || line.starts_with("\\ No newline")
}

fn run_tree_sitter(lang: &str, lines: &[&str], cx: &App) -> Vec<LineHighlights> {
    let mut joined = String::new();
    let mut offsets = Vec::with_capacity(lines.len());
    for (idx, &line) in lines.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
        }
        let start = joined.len();
        let cap = line.floor_char_boundary(line.len().min(MAX_HIGHLIGHT_LINE_BYTES));
        joined.push_str(&line[..cap]);
        offsets.push((start, joined.len()));
    }
    let rope = Rope::from(joined.as_str());
    let mut highlighter = SyntaxHighlighter::new(lang);
    highlighter.update(None, &rope, None);
    let theme = cx.theme().highlight_theme.as_ref();
    let all_styles = highlighter.styles(&(0..joined.len()), theme);

    let mut per_line = vec![Vec::new(); lines.len()];
    let mut line_idx = 0usize;
    for (range, style) in all_styles {
        while line_idx < offsets.len() && offsets[line_idx].1 <= range.start {
            line_idx += 1;
        }
        let mut scan = line_idx;
        while scan < offsets.len() && offsets[scan].0 < range.end {
            let (ls, le) = offsets[scan];
            let s = range.start.max(ls) - ls;
            let e = range.end.min(le) - ls;
            if s < e && lines[scan].is_char_boundary(s) && lines[scan].is_char_boundary(e) {
                per_line[scan].push((s..e, style));
            }
            scan += 1;
        }
    }
    per_line
}

fn run_lexical(lang: LexLanguage, lines: &[&str], p: Palette) -> Vec<LineHighlights> {
    tokenize_lines(lang, lines)
        .into_iter()
        .map(|tokens| {
            tokens
                .into_iter()
                .map(|(range, kind)| (range, token_style(kind, p)))
                .collect()
        })
        .collect()
}

fn token_style(kind: TokenKind, p: Palette) -> HighlightStyle {
    match kind {
        TokenKind::Keyword => HighlightStyle {
            color: Some(rgb(p.accent).into()),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        TokenKind::Type | TokenKind::Heading => HighlightStyle {
            color: Some(rgb(mix(p.fg, p.warning, 65)).into()),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        TokenKind::String => HighlightStyle {
            color: Some(rgb(mix(p.fg, p.success, 70)).into()),
            ..Default::default()
        },
        TokenKind::Comment => HighlightStyle {
            color: Some(rgb(p.muted).into()),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        TokenKind::Number | TokenKind::Attribute => HighlightStyle {
            color: Some(rgb(mix(p.fg, p.warning, 75)).into()),
            ..Default::default()
        },
        TokenKind::Function => HighlightStyle {
            color: Some(rgb(mix(p.fg, p.accent, 75)).into()),
            ..Default::default()
        },
        TokenKind::Property => HighlightStyle {
            color: Some(rgb(mix(p.fg, p.accent, 55)).into()),
            ..Default::default()
        },
    }
}

fn store_cache(key: CacheKey, value: Vec<LineHighlights>) {
    PAGE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= CACHE_CAPACITY {
            cache.pop_front();
        }
        cache.push_back((key, value));
    });
}
