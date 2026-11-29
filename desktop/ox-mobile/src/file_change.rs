//! Bounded, read-only presentation of patch text the signed transcript already holds.
//!
//! The module never opens a file, runs a command or turns a path into I/O. It only
//! splits text that is already in memory and caps how much of it one frame lays out.
//! A line longer than [`BYTES_PER_LINE`] becomes several display rows at a UTF-8
//! boundary; the characters themselves are neither trimmed nor rewritten.

/// How many display rows one tap reveals. Kept equal to the desktop review page.
pub(crate) const PAGE_LINES: usize = 64;

/// Bound for one display row. A generated single-line patch stops being one
/// unbounded text node while every original byte remains reachable.
const BYTES_PER_LINE: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Added,
    Removed,
    Hunk,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Line {
    pub text: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Page {
    pub lines: Vec<Line>,
    /// The patch has more display rows after this page.
    pub more: bool,
}

/// Whether the host's signed transcript carried any patch text at all.
///
/// This is deliberately a byte scan with an early exit: a huge diff is not
/// walked on every frame just to draw a "no diff" label.
pub(crate) fn has_text(diff: &str) -> bool {
    diff.bytes().any(|byte| !byte.is_ascii_whitespace())
}

/// The first `limit` display rows of `diff`, preserving patch text exactly.
///
/// `\n` ends a row and a preceding `\r` is the line terminator, not content.
/// Classification ignores the `---` and `+++` file headers so they do not look
/// like removals and additions.
pub(crate) fn page(diff: &str, limit: usize) -> Page {
    let mut lines = Vec::new();
    let mut more = false;

    'rows: for raw in diff.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let kind = kind(line);
        let mut offset = 0;
        loop {
            if lines.len() >= limit {
                more = true;
                break 'rows;
            }
            let rest = &line[offset..];
            if rest.is_empty() {
                lines.push(Line {
                    text: String::new(),
                    kind,
                });
                break;
            }
            let end = offset + rest.floor_char_boundary(rest.len().min(BYTES_PER_LINE));
            lines.push(Line {
                text: line[offset..end].to_owned(),
                kind,
            });
            offset = end;
            if offset == line.len() {
                break;
            }
        }
    }

    Page { lines, more }
}

fn kind(line: &str) -> Kind {
    if line.starts_with("+++") || line.starts_with("---") {
        Kind::Other
    } else {
        match line.as_bytes().first() {
            Some(b'+') => Kind::Added,
            Some(b'-') => Kind::Removed,
            _ if line.starts_with("@@") => Kind::Hunk,
            _ => Kind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_patch_is_distinguishable_from_a_patch_of_blank_lines() {
        assert!(!has_text(""));
        assert!(!has_text(" \n\t\r\n"));
        assert!(has_text("@@ -0,0 +1 @@\n+hello\n"));
        assert_eq!(page("", PAGE_LINES), Page::default());
    }

    #[test]
    fn header_removal_addition_hunk_and_context_keep_their_kind() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n context\n";
        let page = page(diff, PAGE_LINES);
        assert_eq!(
            page.lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            [
                "diff --git a/x b/x",
                "--- a/x",
                "+++ b/x",
                "@@ -1 +1 @@",
                "-old",
                "+new",
                " context",
            ]
        );
        assert_eq!(
            page.lines.iter().map(|line| line.kind).collect::<Vec<_>>(),
            [
                Kind::Other,
                Kind::Other,
                Kind::Other,
                Kind::Hunk,
                Kind::Removed,
                Kind::Added,
                Kind::Other,
            ]
        );
        assert!(!page.more);
    }

    #[test]
    fn a_page_caps_rows_without_dropping_or_reordering_text() {
        let diff = (1..=100)
            .map(|line| format!("+line {line}\n"))
            .collect::<String>();
        let first = page(&diff, PAGE_LINES);
        assert_eq!(first.lines.len(), PAGE_LINES);
        assert!(first.more);
        assert_eq!(first.lines[0].text, "+line 1");
        assert_eq!(first.lines[PAGE_LINES - 1].text, "+line 64");

        let all = page(&diff, 1_000);
        assert_eq!(all.lines.len(), 100);
        assert!(!all.more);
        assert_eq!(all.lines[99].text, "+line 100");
    }

    #[test]
    fn a_line_exactly_at_the_limit_is_not_more() {
        let page = page("+one\n+two\n", 2);
        assert_eq!(page.lines.len(), 2);
        assert!(!page.more);
    }

    #[test]
    fn a_later_page_continues_without_repeating_a_row() {
        let diff = "+a\n+b\n+c\n+d\n+e\n";
        let first = page(diff, 3);
        let all = page(diff, usize::MAX);
        assert!(first.more);
        assert_eq!(first.lines, all.lines[..3]);
        assert_eq!(
            all.lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["+a", "+b", "+c", "+d", "+e"]
        );
    }

    #[test]
    fn very_long_unicode_lines_split_on_character_boundaries() {
        let body = "🌍".repeat(4_000);
        let diff = format!("+{body}\n+tail\n");
        let first = page(&diff, 1);
        assert_eq!(first.lines.len(), 1);
        assert!(first.more);
        assert!(first.lines[0].text.len() <= BYTES_PER_LINE);
        assert_eq!(first.lines[0].text.chars().next(), Some('+'));
        assert!(
            first.lines[0].text[1..]
                .chars()
                .all(|character| character == '🌍')
        );

        let all = page(&diff, usize::MAX);
        assert!(!all.more);
        assert!(
            all.lines
                .iter()
                .all(|line| line.text.len() <= BYTES_PER_LINE)
        );
        assert_eq!(
            all.lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<String>(),
            format!("+{body}+tail")
        );
    }
}
