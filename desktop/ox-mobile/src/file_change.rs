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
    /// The row begins a line of the patch. A row that continues a line split
    /// at [`BYTES_PER_LINE`] is `false`, so a copy can rejoin the fragments
    /// without inventing a line break inside the original line.
    pub starts_line: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Page {
    pub lines: Vec<Line>,
    /// The patch has more display rows after this page.
    pub more: bool,
}

impl Page {
    /// The exact visible bytes of this page, with a line break only where a
    /// visible row starts a new source line. A first row that is the middle of
    /// a split line, or a last row that is only its beginning, contributes just
    /// its visible bytes. A page with no visible bytes has nothing to copy.
    pub(crate) fn plain(&self) -> Option<String> {
        let mut text = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 && line.starts_line {
                text.push('\n');
            }
            text.push_str(&line.text);
        }
        (!text.is_empty()).then_some(text)
    }
}

/// Whether the host's signed transcript carried any patch text at all.
///
/// This is deliberately a byte scan with an early exit: a huge diff is not
/// walked on every frame just to draw a "no diff" label.
pub(crate) fn has_text(diff: &str) -> bool {
    diff.bytes().any(|byte| !byte.is_ascii_whitespace())
}

/// At most `limit` display rows after `skip`, across the files' patches.
/// Each raw line keeps its classification when split into display rows.
pub(crate) fn page<'a>(
    patches: impl IntoIterator<Item = &'a str>,
    mut skip: usize,
    limit: usize,
) -> Page {
    let mut lines = Vec::new();
    for diff in patches {
        for raw in diff.lines() {
            let kind = kind(raw);
            let mut rest = raw;
            let mut starts_line = true;
            loop {
                let end = rest.floor_char_boundary(rest.len().min(BYTES_PER_LINE));
                if skip > 0 {
                    skip -= 1;
                } else {
                    if lines.len() == limit {
                        return Page { lines, more: true };
                    }
                    lines.push(Line {
                        text: rest[..end].to_owned(),
                        kind,
                        starts_line,
                    });
                }
                starts_line = false;
                rest = &rest[end..];
                if rest.is_empty() {
                    break;
                }
            }
        }
    }
    Page { lines, more: false }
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
        assert_eq!(page([""], 0, PAGE_LINES), Page::default());
    }

    #[test]
    fn header_removal_addition_hunk_and_context_keep_their_kind() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n context\n";
        let page = page([diff], 0, PAGE_LINES);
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
        let first = page([diff.as_str()], 0, PAGE_LINES);
        assert_eq!(first.lines.len(), PAGE_LINES);
        assert!(first.more);
        assert_eq!(first.lines[0].text, "+line 1");
        assert_eq!(first.lines[PAGE_LINES - 1].text, "+line 64");

        let all = page([diff.as_str()], 0, 1_000);
        assert_eq!(all.lines.len(), 100);
        assert!(!all.more);
        assert_eq!(all.lines[99].text, "+line 100");
    }

    #[test]
    fn a_line_exactly_at_the_limit_is_not_more() {
        let page = page(["+one\n+two\n"], 0, 2);
        assert_eq!(page.lines.len(), 2);
        assert!(!page.more);
    }

    #[test]
    fn a_later_page_continues_without_repeating_a_row() {
        let diff = "+a\n+b\n+c\n+d\n+e\n";
        let first = page([diff], 0, 3);
        let second = page([diff], 3, 3);
        assert!(first.more);
        assert!(!second.more);
        assert_eq!(
            second
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["+d", "+e"]
        );
        assert_eq!(page(["+a\n", "+b\n+c\n"], 1, 1).lines[0].text, "+b");
    }

    #[test]
    fn very_long_unicode_lines_split_on_character_boundaries() {
        let body = "🌍".repeat(4_000);
        let diff = format!("+{body}\n+tail\n");
        let first = page([diff.as_str()], 0, 1);
        assert_eq!(first.lines.len(), 1);
        assert!(first.more);
        assert!(first.lines[0].text.len() <= BYTES_PER_LINE);
        assert_eq!(first.lines[0].text.chars().next(), Some('+'));
        assert!(
            first.lines[0].text[1..]
                .chars()
                .all(|character| character == '🌍')
        );

        let all = page([diff.as_str()], 0, usize::MAX);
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

    #[test]
    fn copied_text_keeps_line_order_signs_and_whitespace() {
        let diff = "@@ -1 +1 @@\n-old \n+new\t\n context  \n";
        let text = page([diff], 0, PAGE_LINES).plain().unwrap();
        assert_eq!(text, "@@ -1 +1 @@\n-old \n+new\t\n context  ");
        assert!(!text.ends_with('\n'));

        let blank = page(["+\n\n-\n"], 0, PAGE_LINES).plain().unwrap();
        assert_eq!(blank, "+\n\n-");
    }

    #[test]
    fn a_split_line_is_rejoined_without_an_invented_break() {
        let diff = format!("+{}\n-next\n", "x".repeat(600));
        let whole = page([diff.as_str()], 0, usize::MAX);
        assert_eq!(
            whole.plain().unwrap(),
            format!("+{}\n-next", "x".repeat(600))
        );

        let first_row = page([diff.as_str()], 0, 1);
        assert!(first_row.lines[0].starts_line);
        assert_eq!(first_row.plain().unwrap().len(), BYTES_PER_LINE);
        assert!(!first_row.plain().unwrap().contains('\n'));

        let continuation = page([diff.as_str()], 1, 1);
        assert!(!continuation.lines[0].starts_line);
        assert_eq!(
            continuation.plain().unwrap(),
            "x".repeat(601 - BYTES_PER_LINE)
        );

        let through_next_line = page([diff.as_str()], 0, 3);
        assert_eq!(
            through_next_line.plain().unwrap(),
            format!("+{}\n-next", "x".repeat(600))
        );
    }

    #[test]
    fn a_page_with_no_visible_bytes_has_nothing_to_copy() {
        assert_eq!(page([""], 0, PAGE_LINES).plain(), None);
        assert_eq!(page(["+a\n+b\n"], PAGE_LINES, PAGE_LINES).plain(), None);
        assert_eq!(page(["\n\n"], 0, PAGE_LINES).plain(), Some("\n".into()));
    }
}
