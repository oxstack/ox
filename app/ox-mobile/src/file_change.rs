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
    pub source: Option<usize>,
    /// The row begins a line of the patch. A row that continues a line split
    /// at [`BYTES_PER_LINE`] is `false`, so a copy can rejoin the fragments
    /// without inventing a line break inside the original line.
    pub starts_line: bool,
    pub hunk: Option<usize>,
    pub before_line: Option<usize>,
    pub after_line: Option<usize>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Page {
    pub lines: Vec<Line>,
    /// The patch has more display rows after this page.
    pub more: bool,
    ends_mid_line: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisibleLine {
    pub rows: std::ops::Range<usize>,
    pub text: String,
    pub partial: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisibleRange {
    pub rows: std::ops::Range<usize>,
    pub hunk: usize,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub text: String,
    pub label: String,
    pub partial: bool,
}

impl Page {
    /// Rejoin the visible fragments of the source line that contains `row`.
    /// When it also crosses a page boundary, only the displayed bytes match.
    pub(crate) fn visible_line(&self, row: usize) -> Option<VisibleLine> {
        let before = self.lines.get(..=row)?;
        let start = before
            .iter()
            .rposition(|line| line.starts_line)
            .unwrap_or(0);
        let end = self.lines[row + 1..]
            .iter()
            .position(|line| line.starts_line)
            .map_or(self.lines.len(), |position| row + 1 + position);
        let rows = start..end;
        let text = self.lines[rows.clone()]
            .iter()
            .map(|line| line.text.as_str())
            .collect::<String>();
        (!text.is_empty()).then_some(VisibleLine {
            rows,
            text,
            partial: !self.lines[start].starts_line
                || (end == self.lines.len() && self.ends_mid_line),
        })
    }

    /// Rejoin a contiguous line range inside one visible hunk, computing its before/after line label.
    pub(crate) fn visible_range(&self, anchor_row: usize, end_row: usize) -> Option<VisibleRange> {
        let a = self.visible_line(anchor_row)?;
        let b = self.visible_line(end_row)?;
        let hunk = self.lines.get(a.rows.start)?.hunk?;
        if self.lines.get(b.rows.start)?.hunk != Some(hunk) {
            return None;
        }
        let rows = a.rows.start.min(b.rows.start)..a.rows.end.max(b.rows.end);
        let mut text = String::new();
        let mut before = (None, None);
        let mut after = (None, None);
        for (idx, line) in self.lines[rows.clone()].iter().enumerate() {
            if idx > 0 && line.starts_line {
                text.push('\n');
            }
            text.push_str(&line.text);
            if let Some(n) = line.before_line {
                before.0.get_or_insert(n);
                before.1 = Some(n);
            }
            if let Some(n) = line.after_line {
                after.0.get_or_insert(n);
                after.1 = Some(n);
            }
        }
        if text.is_empty() {
            return None;
        }
        let partial = !self.lines[rows.start].starts_line
            || (rows.end == self.lines.len() && self.ends_mid_line);
        let mut labels = Vec::with_capacity(2);
        for (name, (start, end)) in [("before", before), ("after", after)] {
            if let Some((start, end)) = start.zip(end) {
                labels.push(if start == end {
                    format!("{name} line {start}")
                } else {
                    format!("{name} lines {start}-{end}")
                });
            }
        }
        let mut label = if labels.is_empty() {
            format!("rows {}-{}", rows.start + 1, rows.end)
        } else {
            labels.join(", ")
        };
        if partial {
            label.push_str(" (partial line)");
        }
        Some(VisibleRange {
            rows,
            hunk,
            start_line: after.0.or(before.0),
            end_line: after.1.or(before.1),
            text,
            label,
            partial,
        })
    }

    /// Select all visible rows belonging to the hunk whose `@@` header is at `header_row`.
    pub(crate) fn hunk_range(&self, header_row: usize) -> Option<VisibleRange> {
        let header = self.lines.get(header_row)?;
        if header.kind != Kind::Hunk {
            return None;
        }
        let mut first = None;
        let mut last = None;
        for (idx, line) in self.lines.iter().enumerate().skip(header_row + 1) {
            let Some(h) = line.hunk else {
                break;
            };
            if let Some((_, expected)) = first {
                if h != expected {
                    break;
                }
            } else {
                first = Some((idx, h));
            }
            last = Some(idx);
        }
        let (start, _) = first?;
        self.visible_range(start, last?)
    }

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

fn hunk_start(header: &str) -> Option<(usize, usize)> {
    let mut parts = header.strip_prefix("@@ -")?.split_whitespace();
    let old = parts.next()?.split(',').next()?.parse().ok()?;
    let new = parts
        .next()?
        .strip_prefix('+')?
        .split(',')
        .next()?
        .parse()
        .ok()?;
    (parts.next()? == "@@").then_some((old, new))
}

/// At most `limit` display rows after `skip`, across the files' patches.
/// Each raw line keeps its classification when split into display rows.
pub(crate) fn page<'a>(
    patches: impl IntoIterator<Item = &'a str>,
    mut skip: usize,
    limit: usize,
) -> Page {
    let mut lines = Vec::new();
    let mut hunk_counter = 0usize;
    for diff in patches {
        let mut hunk_coords = None;
        let mut active_hunk: Option<(usize, HunkNumbers)> = None;
        for raw in diff.lines() {
            let source = if raw.starts_with("@@") {
                hunk_coords = hunk_start(raw);
                None
            } else if let Some((old, new)) = hunk_coords.as_mut() {
                let number = match raw.as_bytes().first() {
                    Some(b'-') => Some(*old),
                    Some(b'+' | b' ') => Some(*new),
                    _ => None,
                };
                if raw.starts_with(['-', ' ']) {
                    *old = old.saturating_add(1);
                }
                if raw.starts_with(['+', ' ']) {
                    *new = new.saturating_add(1);
                }
                if number.is_none() && !raw.starts_with('\\') {
                    hunk_coords = None;
                }
                number
            } else {
                None
            };
            let kind = kind(raw);
            if raw.starts_with("diff --git ") {
                active_hunk = None;
            } else if kind == Kind::Hunk
                && let Some(parsed) = HunkNumbers::parse(raw)
            {
                hunk_counter += 1;
                active_hunk = Some((hunk_counter, parsed));
            }
            let (hunk, before_line, after_line) = if kind == Kind::Hunk {
                (None, None, None)
            } else if let Some((h_id, ref mut nums)) = active_hunk {
                match nums.step(raw.as_bytes().first().copied().unwrap_or(0)) {
                    Some((b, a)) => (Some(h_id), b, a),
                    None => (None, None, None),
                }
            } else {
                (None, None, None)
            };
            let mut rest = raw;
            let mut starts_line = true;
            loop {
                let end = rest.floor_char_boundary(rest.len().min(BYTES_PER_LINE));
                if skip > 0 {
                    skip -= 1;
                } else {
                    if lines.len() == limit {
                        return Page {
                            lines,
                            more: true,
                            ends_mid_line: !starts_line,
                        };
                    }
                    lines.push(Line {
                        text: rest[..end].to_owned(),
                        kind,
                        source,
                        starts_line,
                        hunk,
                        before_line,
                        after_line,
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
    Page {
        lines,
        ..Page::default()
    }
}

#[derive(Clone, Copy)]
struct HunkNumbers {
    before_next: usize,
    before_left: usize,
    after_next: usize,
    after_left: usize,
}

impl HunkNumbers {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.strip_prefix("@@ ")?.split_ascii_whitespace();
        let (before_next, before_left) = Self::parse_span(fields.next()?.strip_prefix('-')?)?;
        let (after_next, after_left) = Self::parse_span(fields.next()?.strip_prefix('+')?)?;
        (fields.next() == Some("@@")).then_some(Self {
            before_next,
            before_left,
            after_next,
            after_left,
        })
    }

    fn parse_span(s: &str) -> Option<(usize, usize)> {
        let (start, count) = s.split_once(',').unwrap_or((s, "1"));
        let next: usize = start.parse().ok()?;
        let left: usize = count.parse().ok()?;
        if left > 0 {
            next.checked_add(left)?;
        }
        Some((next, left))
    }

    fn step(&mut self, prefix: u8) -> Option<(Option<usize>, Option<usize>)> {
        match prefix {
            b' ' if self.before_left > 0 && self.after_left > 0 => {
                let b = self.before_next;
                let a = self.after_next;
                self.before_next += 1;
                self.before_left -= 1;
                self.after_next += 1;
                self.after_left -= 1;
                Some((Some(b), Some(a)))
            }
            b'-' if self.before_left > 0 => {
                let b = self.before_next;
                self.before_next += 1;
                self.before_left -= 1;
                Some((Some(b), None))
            }
            b'+' if self.after_left > 0 => {
                let a = self.after_next;
                self.after_next += 1;
                self.after_left -= 1;
                Some((None, Some(a)))
            }
            _ => None,
        }
    }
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
    fn selected_lines_keep_the_visible_bytes_and_mark_page_fragments() {
        let long_line = format!("+{}  ", "🌍".repeat(170));
        let diff = format!("{long_line}\n\n-next\n");
        let complete = page([diff.as_str()], 0, 4);
        let long = complete.visible_line(1).unwrap();
        assert_eq!(long.rows, 0..2);
        assert_eq!(long.text, long_line);
        assert!(!long.partial);
        assert!(complete.visible_line(2).is_none());
        assert!(complete.visible_line(4).is_none());

        let first = page([diff.as_str()], 0, 1).visible_line(0).unwrap();
        let second = page([diff.as_str()], 1, 3);
        let tail = second.visible_line(0).unwrap();
        assert!(first.partial && tail.partial);
        assert_eq!(first.text + &tail.text, long_line);
        assert_eq!(second.visible_line(2).unwrap().text, "-next");
        assert!(
            !page(["+one\n+two\n"], 0, 1)
                .visible_line(0)
                .unwrap()
                .partial
        );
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
