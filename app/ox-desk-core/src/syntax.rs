//! Bounded O(visible page) syntax classification and pure-Rust lexical fallback.
//!
//! Desktop and Mobile run locked `tree-sitter` grammars (`rust`, `python`, `bash`,
//! `json`) for languages compiled into `gpui-component`, and fall back to this
//! zero-dependency byte-range tokenizer for TypeScript, JavaScript, Go, C/C++,
//! Swift, Kotlin, TOML, YAML, Markdown, SQL, CSS, and HTML so `--locked` builds
//! highlight common workspace files without pulling extra grammar crates or
//! exceeding the 16 ms p95 frame budget.
use std::{ops::Range, path::Path};

/// Maximum bytes scanned on any single visible line.
pub const MAX_HIGHLIGHT_LINE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SyntaxBackend {
    /// Name accepted by `gpui_component::highlighter::SyntaxHighlighter` using locked grammars.
    TreeSitter(&'static str),
    /// Fast pure-Rust lexical tokenizer for languages without a locked C grammar.
    Lexical(LexLanguage),
    Plain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum LexLanguage {
    TypeScript,
    JavaScript,
    Go,
    C,
    Swift,
    Kotlin,
    Toml,
    Yaml,
    Markdown,
    Sql,
    Markup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenKind {
    Keyword,
    Type,
    String,
    Comment,
    Number,
    Function,
    Attribute,
    Property,
    Heading,
}

/// Classify a file path to its locked tree-sitter grammar or pure-Rust lexical fallback.
pub fn classify_path(path: &str) -> SyntaxBackend {
    let trimmed = path.trim();
    let p = Path::new(trimmed);
    let file_name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    match file_name.as_str() {
        "cargo.lock" | "cargo.toml" => return SyntaxBackend::Lexical(LexLanguage::Toml),
        "dockerfile" | "makefile" | "justfile" | ".bashrc" | ".zshrc" | ".profile" => {
            return SyntaxBackend::TreeSitter("bash");
        }
        _ => {}
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => SyntaxBackend::TreeSitter("rust"),
        "py" | "pyi" => SyntaxBackend::TreeSitter("python"),
        "sh" | "bash" | "zsh" | "env" => SyntaxBackend::TreeSitter("bash"),
        "json" | "jsonc" | "jsonl" => SyntaxBackend::TreeSitter("json"),
        "ts" | "tsx" | "mts" | "cts" => SyntaxBackend::Lexical(LexLanguage::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => SyntaxBackend::Lexical(LexLanguage::JavaScript),
        "go" => SyntaxBackend::Lexical(LexLanguage::Go),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "m" | "mm" => {
            SyntaxBackend::Lexical(LexLanguage::C)
        }
        "swift" => SyntaxBackend::Lexical(LexLanguage::Swift),
        "kt" | "kts" | "java" => SyntaxBackend::Lexical(LexLanguage::Kotlin),
        "toml" | "ini" | "cfg" => SyntaxBackend::Lexical(LexLanguage::Toml),
        "yml" | "yaml" => SyntaxBackend::Lexical(LexLanguage::Yaml),
        "md" | "markdown" | "mdx" => SyntaxBackend::Lexical(LexLanguage::Markdown),
        "sql" => SyntaxBackend::Lexical(LexLanguage::Sql),
        "html" | "htm" | "xml" | "svg" | "css" | "scss" | "qml" => {
            SyntaxBackend::Lexical(LexLanguage::Markup)
        }
        _ => SyntaxBackend::Plain,
    }
}

/// Tokenize a bounded visible slice of lines (`O(visible_lines)`), tracking multi-line
/// `/* ... */` comments across the visible slice and capping each line at 512 bytes.
pub fn tokenize_lines(lang: LexLanguage, lines: &[&str]) -> Vec<Vec<(Range<usize>, TokenKind)>> {
    let mut in_block_comment = false;
    lines
        .iter()
        .map(|line| {
            let cap = line.floor_char_boundary(line.len().min(MAX_HIGHLIGHT_LINE_BYTES));
            let slice = &line[..cap];
            match lang {
                LexLanguage::Markdown => tokenize_markdown_line(slice),
                LexLanguage::Toml => tokenize_toml_line(slice),
                LexLanguage::Yaml => tokenize_yaml_line(slice),
                _ => tokenize_code_line(lang, slice, &mut in_block_comment),
            }
        })
        .collect()
}

fn tokenize_markdown_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        spans.push((indent..line.len(), TokenKind::Heading));
        return spans;
    }
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        spans.push((indent..line.len(), TokenKind::Comment));
        return spans;
    }
    if trimmed.starts_with('>') {
        spans.push((indent..line.len(), TokenKind::Comment));
        return spans;
    }
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            spans.push((start..i, TokenKind::String));
        } else {
            i += 1;
        }
    }
    spans
}

fn tokenize_toml_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        spans.push((indent..line.len(), TokenKind::Comment));
        return spans;
    }
    if trimmed.starts_with('[') {
        let end = line.find('#').unwrap_or(line.len());
        spans.push((indent..end, TokenKind::Heading));
        if end < line.len() {
            spans.push((end..line.len(), TokenKind::Comment));
        }
        return spans;
    }
    let mut cursor = indent;
    if let Some(eq_rel) = line[indent..].find('=') {
        let eq = indent + eq_rel;
        let key = line[indent..eq].trim_end();
        if !key.is_empty() && !key.contains('"') {
            spans.push((indent..indent + key.len(), TokenKind::Property));
            cursor = eq + 1;
        }
    }
    scan_literals_and_hash_comment(line, bytes, cursor, &["true", "false"], &mut spans);
    spans
}

fn tokenize_yaml_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        spans.push((indent..line.len(), TokenKind::Comment));
        return spans;
    }
    let after_dash = if let Some(rest) = trimmed.strip_prefix("- ") {
        line.len() - rest.len()
    } else {
        indent
    };
    let mut cursor = after_dash;
    if let Some(colon_rel) = line[after_dash..].find(':') {
        let colon = after_dash + colon_rel;
        let next = bytes.get(colon + 1).copied();
        if next.is_none() || next == Some(b' ') {
            let key = &line[after_dash..colon];
            if !key.is_empty() && !key.contains(['"', '\'']) {
                spans.push((after_dash..colon, TokenKind::Property));
                cursor = colon + 1;
            }
        }
    }
    scan_literals_and_hash_comment(
        line,
        bytes,
        cursor,
        &["true", "false", "null", "yes", "no"],
        &mut spans,
    );
    spans
}

fn scan_literals_and_hash_comment(
    line: &str,
    bytes: &[u8],
    mut i: usize,
    keywords: &[&str],
    spans: &mut Vec<(Range<usize>, TokenKind)>,
) {
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            spans.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i, b);
            spans.push((i..end, TokenKind::String));
            i = end;
            continue;
        }
        if b.is_ascii_digit() && (i == 0 || !is_ident_continue(bytes[i - 1])) {
            let end = scan_number(bytes, i);
            spans.push((i..end, TokenKind::Number));
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let end = scan_ident(bytes, i);
            let word = &line[i..end];
            if keywords.contains(&word) {
                spans.push((i..end, TokenKind::Keyword));
            }
            i = end;
            continue;
        }
        i += 1;
    }
}

fn tokenize_code_line(
    lang: LexLanguage,
    line: &str,
    in_block_comment: &mut bool,
) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    if *in_block_comment {
        if let Some(close) = find_bytes(bytes, 0, b"*/") {
            let end = close + 2;
            spans.push((0..end, TokenKind::Comment));
            *in_block_comment = false;
            i = end;
        } else {
            spans.push((0..bytes.len(), TokenKind::Comment));
            return spans;
        }
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            spans.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        if lang == LexLanguage::Sql && b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            spans.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if let Some(close) = find_bytes(bytes, i + 2, b"*/") {
                let end = close + 2;
                spans.push((i..end, TokenKind::Comment));
                i = end;
                continue;
            } else {
                spans.push((i..bytes.len(), TokenKind::Comment));
                *in_block_comment = true;
                break;
            }
        }
        if lang == LexLanguage::Markup && b == b'<' && bytes.get(i + 1..i + 4) == Some(b"!--") {
            if let Some(close) = find_bytes(bytes, i + 4, b"-->") {
                let end = close + 3;
                spans.push((i..end, TokenKind::Comment));
                i = end;
                continue;
            } else {
                spans.push((i..bytes.len(), TokenKind::Comment));
                break;
            }
        }
        if lang == LexLanguage::C && b == b'#' && line[..i].trim().is_empty() {
            let end = scan_ident(bytes, i + 1);
            spans.push((i..end.max(i + 1), TokenKind::Attribute));
            i = end.max(i + 1);
            continue;
        }
        if b == b'@' && bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
            let end = scan_ident(bytes, i + 1);
            spans.push((i..end, TokenKind::Attribute));
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            let end = scan_quoted(bytes, i, b);
            spans.push((i..end, TokenKind::String));
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            spans.push((i..end, TokenKind::Number));
            i = end;
            continue;
        }
        if lang == LexLanguage::Markup && b == b'<' {
            let mut tag_start = i + 1;
            if bytes.get(tag_start) == Some(&b'/') {
                tag_start += 1;
            }
            if bytes.get(tag_start).is_some_and(|&c| is_ident_start(c)) {
                let end = scan_ident(bytes, tag_start);
                spans.push((tag_start..end, TokenKind::Keyword));
                i = end;
                continue;
            }
        }
        if is_ident_start(b) {
            let end = scan_ident(bytes, i);
            let word = &line[i..end];
            if is_keyword(lang, word) {
                spans.push((i..end, TokenKind::Keyword));
            } else if is_builtin_type(lang, word) || looks_like_type_name(word) {
                spans.push((i..end, TokenKind::Type));
            } else if next_non_ws(bytes, end) == Some(b'(') {
                spans.push((i..end, TokenKind::Function));
            } else if next_non_ws(bytes, end) == Some(b':') && bytes.get(end + 1) != Some(&b':') {
                spans.push((i..end, TokenKind::Property));
            }
            i = end;
            continue;
        }
        i += 1;
    }

    spans
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && quote != b'`' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if bytes[i] == b'0'
        && bytes
            .get(i + 1)
            .is_some_and(|c| matches!(c, b'x' | b'X' | b'b' | b'B' | b'o' | b'O'))
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        return i;
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_digit()
            || matches!(bytes[i], b'_' | b'.' | b'e' | b'E' | b'f' | b'u' | b'i'))
    {
        i += 1;
    }
    i
}

fn scan_ident(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && is_ident_continue(bytes[i]) {
        i += 1;
    }
    i
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'-'
}

fn next_non_ws(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    bytes.get(i).copied()
}

fn find_bytes(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= haystack.len() || needle.is_empty() || haystack.len() - from < needle.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|pos| from + pos)
}

fn looks_like_type_name(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn is_keyword(lang: LexLanguage, word: &str) -> bool {
    match lang {
        LexLanguage::TypeScript | LexLanguage::JavaScript => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "keyof"
                | "let"
                | "namespace"
                | "new"
                | "null"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "satisfies"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "yield"
        ),
        LexLanguage::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        LexLanguage::C => matches!(
            word,
            "auto"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "explicit"
                | "extern"
                | "false"
                | "for"
                | "goto"
                | "if"
                | "inline"
                | "namespace"
                | "new"
                | "noexcept"
                | "nullptr"
                | "NULL"
                | "override"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typedef"
                | "typename"
                | "union"
                | "using"
                | "virtual"
                | "volatile"
                | "while"
        ),
        LexLanguage::Swift => matches!(
            word,
            "actor"
                | "as"
                | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "continue"
                | "default"
                | "defer"
                | "do"
                | "else"
                | "enum"
                | "extension"
                | "false"
                | "for"
                | "func"
                | "guard"
                | "if"
                | "import"
                | "in"
                | "init"
                | "let"
                | "nil"
                | "private"
                | "protocol"
                | "public"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "switch"
                | "throw"
                | "throws"
                | "true"
                | "try"
                | "var"
                | "where"
                | "while"
        ),
        LexLanguage::Kotlin => matches!(
            word,
            "abstract"
                | "as"
                | "break"
                | "by"
                | "catch"
                | "class"
                | "companion"
                | "const"
                | "continue"
                | "data"
                | "do"
                | "else"
                | "enum"
                | "false"
                | "final"
                | "finally"
                | "for"
                | "fun"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "interface"
                | "internal"
                | "is"
                | "new"
                | "null"
                | "object"
                | "open"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sealed"
                | "static"
                | "super"
                | "suspend"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "val"
                | "var"
                | "void"
                | "when"
                | "while"
        ),
        LexLanguage::Sql => {
            word.eq_ignore_ascii_case("select")
                || word.eq_ignore_ascii_case("from")
                || word.eq_ignore_ascii_case("where")
                || word.eq_ignore_ascii_case("insert")
                || word.eq_ignore_ascii_case("into")
                || word.eq_ignore_ascii_case("update")
                || word.eq_ignore_ascii_case("delete")
                || word.eq_ignore_ascii_case("create")
                || word.eq_ignore_ascii_case("table")
                || word.eq_ignore_ascii_case("index")
                || word.eq_ignore_ascii_case("join")
                || word.eq_ignore_ascii_case("left")
                || word.eq_ignore_ascii_case("inner")
                || word.eq_ignore_ascii_case("on")
                || word.eq_ignore_ascii_case("and")
                || word.eq_ignore_ascii_case("or")
                || word.eq_ignore_ascii_case("not")
                || word.eq_ignore_ascii_case("null")
                || word.eq_ignore_ascii_case("order")
                || word.eq_ignore_ascii_case("by")
                || word.eq_ignore_ascii_case("group")
                || word.eq_ignore_ascii_case("limit")
                || word.eq_ignore_ascii_case("primary")
                || word.eq_ignore_ascii_case("key")
        }
        LexLanguage::Markup => matches!(word, "import" | "media" | "keyframes" | "important"),
        LexLanguage::Toml | LexLanguage::Yaml | LexLanguage::Markdown => false,
    }
}

fn is_builtin_type(lang: LexLanguage, word: &str) -> bool {
    match lang {
        LexLanguage::TypeScript | LexLanguage::JavaScript => matches!(
            word,
            "any"
                | "bigint"
                | "boolean"
                | "never"
                | "number"
                | "object"
                | "string"
                | "symbol"
                | "unknown"
        ),
        LexLanguage::Go => matches!(
            word,
            "any"
                | "bool"
                | "byte"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
        ),
        LexLanguage::C => matches!(
            word,
            "bool"
                | "char"
                | "double"
                | "float"
                | "int"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "long"
                | "short"
                | "size_t"
                | "ssize_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "unsigned"
                | "void"
        ),
        LexLanguage::Swift | LexLanguage::Kotlin => matches!(
            word,
            "Bool" | "Boolean" | "Double" | "Float" | "Int" | "Long" | "String" | "UInt"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_locked_tree_sitter_and_fallback_languages() {
        assert_eq!(
            classify_path("app/ox-host/src/engine.rs"),
            SyntaxBackend::TreeSitter("rust")
        );
        assert_eq!(
            classify_path("app/ci/pr_scope.py"),
            SyntaxBackend::TreeSitter("python")
        );
        assert_eq!(
            classify_path("install.sh"),
            SyntaxBackend::TreeSitter("bash")
        );
        assert_eq!(
            classify_path("package.json"),
            SyntaxBackend::TreeSitter("json")
        );
        assert_eq!(
            classify_path("web/review.tsx"),
            SyntaxBackend::Lexical(LexLanguage::TypeScript)
        );
        assert_eq!(
            classify_path("cmd/server/main.go"),
            SyntaxBackend::Lexical(LexLanguage::Go)
        );
        assert_eq!(
            classify_path("Cargo.toml"),
            SyntaxBackend::Lexical(LexLanguage::Toml)
        );
    }

    #[test]
    fn tokenizes_typescript_and_bounds_oversized_unicode_lines() {
        let lines = [
            "/* block start",
            "   end */ export async function loadDiff(limit: number): Promise<string> {",
            "  const tag = \"Host Git\"; // comment",
        ];
        let spans = tokenize_lines(LexLanguage::TypeScript, &lines);
        assert_eq!(spans[0], vec![(0..lines[0].len(), TokenKind::Comment)]);
        assert!(spans[1].iter().any(|(_, k)| *k == TokenKind::Comment));
        assert!(spans[1].iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(spans[1].iter().any(|(_, k)| *k == TokenKind::Function));
        assert!(spans[1].iter().any(|(_, k)| *k == TokenKind::Type));
        assert!(spans[2].iter().any(|(_, k)| *k == TokenKind::String));
        assert!(spans[2].iter().any(|(_, k)| *k == TokenKind::Comment));

        let huge = "🦀".repeat(1000);
        let bounded = tokenize_lines(LexLanguage::Go, &[huge.as_str()]);
        assert!(
            bounded[0]
                .iter()
                .all(|(r, _)| r.end <= MAX_HIGHLIGHT_LINE_BYTES)
        );
    }
}
