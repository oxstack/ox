//! Bound layout work even for generated single-line patches. Copy uses the original data.
use ox_desk_core::transcript::item::FileChange;
use std::{
    ops::Range,
    sync::{Arc, Weak},
};

#[derive(Clone, Default)]
pub(super) struct Cursor {
    file: usize,
    byte: usize,
    source: Option<Weak<str>>,
    hunk: Option<Hunk>,
    numbers: Option<Numbers>,
}

#[derive(Clone, Copy)]
struct Hunk {
    start: usize,
    before: RangeCursor,
    after: RangeCursor,
}

#[derive(Clone, Copy)]
struct RangeCursor {
    next: usize,
    left: usize,
}

impl RangeCursor {
    fn parse(s: &str) -> Option<Self> {
        let (start, count) = s.split_once(',').unwrap_or((s, "1"));
        let next: usize = start.parse().ok()?;
        let left: usize = count.parse().ok()?;
        if left > 0 {
            next.checked_add(left)?;
        }
        Some(Self { next, left })
    }

    fn take(&mut self) -> Option<usize> {
        if self.left == 0 {
            return None;
        }
        let number = self.next;
        self.left -= 1;
        self.next += 1;
        Some(number)
    }
}

impl Hunk {
    fn parse(line: &str, start: usize) -> Option<Self> {
        let mut fields = line.strip_prefix("@@ ")?.split_ascii_whitespace();
        let before = RangeCursor::parse(fields.next()?.strip_prefix('-')?)?;
        let after = RangeCursor::parse(fields.next()?.strip_prefix('+')?)?;
        (fields.next() == Some("@@")).then_some(Self {
            start,
            before,
            after,
        })
    }

    fn numbers(&mut self, prefix: u8) -> Option<Numbers> {
        let (before, after) = match prefix {
            b' ' if self.before.left > 0 && self.after.left > 0 => {
                (self.before.take(), self.after.take())
            }
            b'-' => (Some(self.before.take()?), None),
            b'+' => (None, Some(self.after.take()?)),
            _ => return None,
        };
        Some(Numbers { before, after })
    }
}

#[derive(Clone, Copy)]
struct Numbers {
    before: Option<usize>,
    after: Option<usize>,
}

#[derive(Clone)]
pub(super) struct Location {
    file: usize,
    hunk: usize,
    bytes: Range<usize>,
    numbers: Numbers,
}

impl Location {
    pub fn source<'a>(&self, patches: &[&'a FileChange]) -> &'a Arc<str> {
        &patches[self.file].diff
    }

    pub fn label(&self) -> String {
        match (self.numbers.before, self.numbers.after) {
            (Some(before), None) => format!("−{before}"),
            (None, Some(after)) => format!("+{after}"),
            (_, Some(after)) => after.to_string(),
            (None, None) => unreachable!("a known location has line numbers"),
        }
    }

    pub fn before_number(&self) -> Option<usize> {
        self.numbers.before
    }

    pub fn after_number(&self) -> Option<usize> {
        self.numbers.after
    }

    pub fn target_line(&self) -> usize {
        self.numbers
            .after
            .or(self.numbers.before)
            .unwrap_or(1)
            .max(1)
    }

    pub fn description(&self) -> String {
        let Numbers { before, after } = self.numbers;
        match (before, after) {
            (Some(before), Some(after)) => {
                format!("Select context line {before} before, {after} after")
            }
            (Some(before), None) => format!("Select removed line {before}"),
            (None, Some(after)) => format!("Select added line {after}"),
            (None, None) => unreachable!("a known location has line numbers"),
        }
    }
}

pub(super) struct Line {
    pub text: String,
    pub location: Option<Location>,
}

pub(super) struct Page {
    pub lines: Vec<Line>,
    pub next: Option<Cursor>,
}

pub(super) fn page(patches: &[&FileChange], mut at: Cursor) -> Page {
    const LINE_LIMIT: usize = 64;
    const BYTES_PER_LINE: usize = 512;
    let mut lines = Vec::new();
    if patches.get(at.file).is_none_or(|patch| {
        at.source
            .as_ref()
            .is_some_and(|source| !Weak::ptr_eq(source, &Arc::downgrade(&patch.diff)))
            || at.byte > patch.diff.len()
            || !patch.diff.is_char_boundary(at.byte)
    }) {
        at = Cursor::default();
    }
    while let Some(patch) = patches.get(at.file) {
        if at.byte == patch.diff.len() {
            at = Cursor {
                file: at.file + 1,
                ..Default::default()
            };
            continue;
        }
        if lines.len() == LINE_LIMIT {
            at.source = Some(Arc::downgrade(&patch.diff));
            return Page {
                lines,
                next: Some(at),
            };
        }
        let remaining = &patch.diff[at.byte..];
        let bounded =
            &remaining[..remaining.floor_char_boundary(remaining.len().min(BYTES_PER_LINE))];
        let chunk = bounded.split_inclusive('\n').next().unwrap();
        if at.byte == 0 || patch.diff.as_bytes()[at.byte - 1] == b'\n' {
            if chunk.starts_with("@@") {
                at.hunk = Hunk::parse(chunk, at.byte);
            } else if chunk.starts_with("diff --git ") {
                at.hunk = None;
            }
            at.numbers = at
                .hunk
                .as_mut()
                .and_then(|hunk| hunk.numbers(chunk.as_bytes()[0]));
        }
        lines.push(Line {
            text: chunk.trim_end_matches(['\r', '\n']).to_owned(),
            location: at.numbers.zip(at.hunk).map(|(numbers, hunk)| Location {
                file: at.file,
                hunk: hunk.start,
                bytes: at.byte..at.byte + chunk.len(),
                numbers,
            }),
        });
        at.byte += chunk.len();
    }
    Page { lines, next: None }
}

/// The first `count` pages as one. Every page keeps its own bound, so opening a generated file
/// stays cheap until the reader asks for more of it.
pub(super) fn pages(patches: &[&FileChange], count: usize) -> Page {
    let mut shown = page(patches, Cursor::default());
    for _ in 1..count {
        let Some(next) = shown.next.take() else { break };
        let more = page(patches, next);
        shown.lines.extend(more.lines);
        shown.next = more.next;
    }
    shown
}

/// Where the newest patch first changes the file, as a line of the file it left behind.
pub(super) fn first_changed_line(patches: &[&FileChange]) -> Option<usize> {
    patches.iter().rev().find_map(|patch| {
        let mut hunk = None;
        for line in patch.diff.lines() {
            if line.starts_with("@@") {
                hunk = Hunk::parse(line, 0);
            } else if let (Some(hunk), Some(&prefix)) = (&mut hunk, line.as_bytes().first()) {
                if matches!(prefix, b'+' | b'-') {
                    return Some(hunk.after.next.max(1));
                }
                hunk.numbers(prefix);
            }
        }
        None
    })
}

/// The anchors belong to one displayed patch revision. The original text stays shareable
/// with the transcript until the user adds or discards the selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SplitKind {
    Context,
    Removed,
    Added,
}

#[derive(Clone)]
pub(super) struct SplitCell {
    pub line_index: usize,
    pub text: String,
    pub location: Location,
    pub kind: SplitKind,
}

pub(super) enum SplitRow {
    Header {
        line_index: usize,
        text: String,
    },
    Pair {
        left: Option<SplitCell>,
        right: Option<SplitCell>,
    },
}

/// Align a bounded page of unified diff lines into side-by-side removed/added pairs (`O(lines.len())`).
pub(super) fn split_rows(lines: &[Line]) -> Vec<SplitRow> {
    let mut out = Vec::with_capacity(lines.len());
    let mut pending_removed: Vec<SplitCell> = Vec::new();
    let mut pending_added: Vec<SplitCell> = Vec::new();

    let flush =
        |removed: &mut Vec<SplitCell>, added: &mut Vec<SplitCell>, out: &mut Vec<SplitRow>| {
            let count = removed.len().max(added.len());
            let mut r_iter = removed.drain(..);
            let mut a_iter = added.drain(..);
            for _ in 0..count {
                out.push(SplitRow::Pair {
                    left: r_iter.next(),
                    right: a_iter.next(),
                });
            }
        };

    for (line_index, line) in lines.iter().enumerate() {
        let Some(location) = line.location.clone() else {
            flush(&mut pending_removed, &mut pending_added, &mut out);
            out.push(SplitRow::Header {
                line_index,
                text: line.text.clone(),
            });
            continue;
        };
        match (location.before_number(), location.after_number()) {
            (Some(_), None) => {
                if !pending_added.is_empty() {
                    flush(&mut pending_removed, &mut pending_added, &mut out);
                }
                pending_removed.push(SplitCell {
                    line_index,
                    text: line.text.clone(),
                    location,
                    kind: SplitKind::Removed,
                });
            }
            (None, Some(_)) => {
                pending_added.push(SplitCell {
                    line_index,
                    text: line.text.clone(),
                    location,
                    kind: SplitKind::Added,
                });
            }
            (Some(_), Some(_)) => {
                flush(&mut pending_removed, &mut pending_added, &mut out);
                let cell = SplitCell {
                    line_index,
                    text: line.text.clone(),
                    location,
                    kind: SplitKind::Context,
                };
                out.push(SplitRow::Pair {
                    left: Some(cell.clone()),
                    right: Some(cell),
                });
            }
            (None, None) => {
                flush(&mut pending_removed, &mut pending_added, &mut out);
                out.push(SplitRow::Header {
                    line_index,
                    text: line.text.clone(),
                });
            }
        }
    }
    flush(&mut pending_removed, &mut pending_added, &mut out);
    out
}

/// Select every visible line in the hunk introduced by `lines[header_index]` (`@@ ... @@`).
pub(super) fn select_hunk(
    patches: &[&FileChange],
    lines: &[Line],
    header_index: usize,
) -> Option<Selection> {
    let mut first: Option<Location> = None;
    let mut last: Option<Location> = None;
    for line in lines.get(header_index + 1..)? {
        let Some(loc) = &line.location else {
            break;
        };
        if let Some(ref f) = first {
            if f.file != loc.file || f.hunk != loc.hunk {
                break;
            }
        } else {
            first = Some(loc.clone());
        }
        last = Some(loc.clone());
    }
    let anchor = first?;
    let end = last?;
    let source = anchor.source(patches).clone();
    let initial = Selection::select(None, source.clone(), anchor);
    Some(Selection::select(Some(initial), source, end))
}

#[derive(Clone)]
pub(super) struct Selection {
    source: Arc<str>,
    anchor: Location,
    end: Location,
}

impl Selection {
    pub fn target_line(&self) -> usize {
        self.anchor.target_line().min(self.end.target_line()).max(1)
    }
}

#[derive(Clone)]
pub(super) struct Excerpt {
    start_line: usize,
    end_line: usize,
    pub label: String,
    file: usize,
    source: Arc<str>,
    bytes: Range<usize>,
}

impl Excerpt {
    pub fn same_range(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
            && self.file == other.file
            && self.bytes == other.bytes
    }

    pub fn snippet(&self) -> &str {
        &self.source[self.bytes.clone()]
    }

    pub fn matches_patch(&self, patches: &[&FileChange]) -> bool {
        patches
            .get(self.file)
            .is_some_and(|patch| Arc::ptr_eq(&patch.diff, &self.source))
            && self.bytes.end <= self.source.len()
    }
    #[cfg(test)]
    pub fn matches(&self, patches: &[&FileChange], range: Option<&Selection>) -> bool {
        patches
            .get(self.file)
            .is_some_and(|patch| Arc::ptr_eq(&patch.diff, &self.source))
            && range.is_some_and(|range| {
                Arc::ptr_eq(&range.source, &self.source)
                    && range.anchor.file == self.file
                    && range.bytes() == self.bytes
            })
    }

    pub fn context(&self, path: &str) -> ox_desk_core::mentions::ComposerContext {
        ox_desk_core::mentions::ComposerContext::DiffRange {
            path: path.into(),
            start_line: self.start_line,
            end_line: self.end_line,
            excerpt: self.source[self.bytes.clone()].into(),
            note: Some(self.label.clone()),
        }
    }
}

/// Build `ComposerContext::DiffRange` composer context chips from one or more
/// staged hunk/line-range excerpts, optional diff scope tag, and optional review note.
pub(super) const REVIEW_CONTEXT_FULL_NOTICE: &str =
    "Composer context is full (16 items). Remove a context item before adding another review note.";

/// Stage review diff ranges into `contexts` (bounded by `MAX_QUEUE_DEPTH`).
/// Returns `Err(REVIEW_CONTEXT_FULL_NOTICE)` without mutating `contexts` when zero slots remain,
/// so the caller keeps the user's inline review note and selection intact.
pub(super) fn try_stage_review_contexts(
    contexts: &mut Vec<ox_desk_core::mentions::ComposerContext>,
    path: &str,
    scope_tag: Option<&str>,
    excerpts: &[Excerpt],
    note: &str,
) -> Result<usize, &'static str> {
    let available = ox_desk_core::mentions::MAX_QUEUE_DEPTH.saturating_sub(contexts.len());
    let staged = review_contexts(path, scope_tag, excerpts, note, available);
    if staged.is_empty() {
        return Err(REVIEW_CONTEXT_FULL_NOTICE);
    }
    let added = staged.len();
    contexts.extend(staged);
    Ok(added)
}

pub(super) fn review_contexts(
    path: &str,
    scope_tag: Option<&str>,
    excerpts: &[Excerpt],
    note: &str,
    available_slots: usize,
) -> Vec<ox_desk_core::mentions::ComposerContext> {
    if excerpts.is_empty() || available_slots == 0 {
        return Vec::new();
    }
    let trimmed_note = note.trim();
    let scope_prefix = scope_tag.map(str::trim).filter(|s| !s.is_empty());
    if excerpts.len() == 1 && trimmed_note.is_empty() && scope_prefix.is_none() {
        return vec![excerpts[0].context(path)];
    }

    let total = excerpts.len();
    let format_meta = |range_desc: String| -> String {
        let mut meta = match scope_prefix {
            Some(tag) => format!("[{tag}] {range_desc}"),
            None => range_desc,
        };
        if !trimmed_note.is_empty() {
            meta.push_str(" — ");
            meta.push_str(trimmed_note);
        }
        meta
    };

    let individual_count = if total <= available_slots {
        total
    } else {
        available_slots.saturating_sub(1)
    };
    let mut out = Vec::with_capacity(total.min(available_slots));
    for (idx, excerpt) in excerpts.iter().take(individual_count).enumerate() {
        let range_desc = if total > 1 {
            format!("Range {}/{total} ({})", idx + 1, excerpt.label)
        } else {
            excerpt.label.clone()
        };
        out.push(ox_desk_core::mentions::ComposerContext::DiffRange {
            path: path.into(),
            start_line: excerpt.start_line,
            end_line: excerpt.end_line,
            excerpt: excerpt.snippet().into(),
            note: Some(format_meta(range_desc)),
        });
    }
    if individual_count < total {
        let tail = &excerpts[individual_count..];
        let start_line = tail.iter().map(|e| e.start_line).min().unwrap_or(1);
        let end_line = tail.iter().map(|e| e.end_line).max().unwrap_or(start_line);
        let mut combined_excerpt = String::new();
        let mut labels = Vec::with_capacity(tail.len());
        for (offset, excerpt) in tail.iter().enumerate() {
            if offset > 0 {
                if !combined_excerpt.ends_with('\n') {
                    combined_excerpt.push('\n');
                }
                combined_excerpt.push_str("...\n");
            }
            combined_excerpt.push_str(excerpt.snippet());
            labels.push(format!(
                "Range {}/{total} ({})",
                individual_count + offset + 1,
                excerpt.label
            ));
        }
        out.push(ox_desk_core::mentions::ComposerContext::DiffRange {
            path: path.into(),
            start_line,
            end_line,
            excerpt: combined_excerpt,
            note: Some(format_meta(labels.join("; "))),
        });
    }
    out
}

impl Selection {
    pub fn select(previous: Option<Self>, source: Arc<str>, line: Location) -> Self {
        let anchor = previous
            .filter(|previous| previous.same_hunk(&source, &line))
            .map_or_else(|| line.clone(), |previous| previous.anchor);
        Self {
            source,
            anchor,
            end: line,
        }
    }

    fn same_hunk(&self, source: &Arc<str>, line: &Location) -> bool {
        Arc::ptr_eq(&self.source, source)
            && self.anchor.file == line.file
            && self.anchor.hunk == line.hunk
    }

    fn bytes(&self) -> Range<usize> {
        self.anchor.bytes.start.min(self.end.bytes.start)
            ..self.anchor.bytes.end.max(self.end.bytes.end)
    }

    pub fn includes(&self, patches: &[&FileChange], line: &Location) -> bool {
        self.same_hunk(line.source(patches), line) && self.bytes().contains(&line.bytes.start)
    }

    pub fn excerpt(&self, patches: &[&FileChange], lines: &[Line]) -> Option<Excerpt> {
        let mut before = (None, None);
        let mut after = (None, None);
        let mut edges = (false, false);
        for line in lines.iter().filter_map(|line| line.location.as_ref()) {
            if !self.includes(patches, line) {
                continue;
            }
            edges.0 |= line.bytes.start == self.anchor.bytes.start;
            edges.1 |= line.bytes.start == self.end.bytes.start;
            if let Some(n) = line.numbers.before {
                before.0.get_or_insert(n);
                before.1 = Some(n);
            }
            if let Some(n) = line.numbers.after {
                after.0.get_or_insert(n);
                after.1 = Some(n);
            }
        }
        if !edges.0 || !edges.1 {
            return None;
        }
        let bytes = self.bytes();
        let partial = (bytes.start > 0 && self.source.as_bytes()[bytes.start - 1] != b'\n')
            || (bytes.end < self.source.len() && self.source.as_bytes()[bytes.end - 1] != b'\n');
        let mut labels = Vec::with_capacity(2);
        for (name, (start, end)) in [("before", before), ("after", after)] {
            if let Some((start, end)) = start.zip(end) {
                labels.push(if start == end {
                    format!("{name} line {start}")
                } else {
                    format!("{name} lines {start}–{end}")
                });
            }
        }
        let mut label = labels.join(", ");
        if partial {
            label.push_str(" (partial line)");
        }
        Some(Excerpt {
            start_line: after.0.or(before.0)?,
            end_line: after.1.or(before.1)?,
            label,
            file: self.anchor.file,
            source: self.source.clone(),
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> FileChange {
        FileChange::new("src/cache.rs", text)
    }

    #[test]
    fn range_keeps_both_revision_coordinates_and_the_existing_draft() {
        let file = file(
            "--- a/src/cache.rs\n+++ b/src/cache.rs\n@@ -6,2 +10,3 @@\n keep\n-old\n+new\n+tail\n",
        );
        let patches = [&file];
        let page = page(&patches, Cursor::default());
        let choose = |range, index: usize| {
            let location = page.lines[index].location.as_ref().unwrap();
            Selection::select(range, location.source(&patches).clone(), location.clone())
        };
        assert!(page.lines[..3].iter().all(|line| line.location.is_none()));
        let range = choose(Some(choose(None, 6)), 4);
        let excerpt = range.excerpt(&patches, &page.lines).unwrap();
        assert_eq!(excerpt.label, "before line 7, after lines 11–12");
        assert_eq!(
            ox_desk_core::mentions::attributed(
                "Check the timeout",
                &[excerpt.context("src/cache.rs")]
            ),
            "Check the timeout\n\n### Diff · src/cache.rs:11-12\n\n```diff\n-old\n+new\n+tail\n```\n\nNote: before line 7, after lines 11–12"
        );
        let replacement = self::file("@@ -6 +10 @@\n-old\n+different\n");
        let replacement_patches = [&replacement];
        let replacement_page = self::page(&replacement_patches, Cursor::default());
        assert!(
            range
                .excerpt(&replacement_patches, &replacement_page.lines)
                .is_none()
        );
        assert!(excerpt.matches(&patches, Some(&range)));
        assert!(!excerpt.matches(&replacement_patches, Some(&range)));
    }

    #[test]
    fn hunk_and_page_boundaries_do_not_invent_contiguous_lines() {
        let body = format!(
            "@@ -1,64 +1,64 @@\n{}@@ -140 +152 @@\n-end\n+new\n",
            " context\n".repeat(64)
        );
        let patch = file(&body);
        let patches = [&patch];
        let first = page(&patches, Cursor::default());
        let next = first.next.unwrap();
        let second = page(&patches, next.clone());
        let select = |previous, index: usize| {
            let location = second.lines[index].location.as_ref().unwrap();
            Selection::select(
                previous,
                location.source(&patches).clone(),
                location.clone(),
            )
        };
        assert_eq!(second.lines[0].location.as_ref().unwrap().label(), "64");
        let selection = select(Some(select(None, 0)), 2);
        assert_eq!(
            selection.excerpt(&patches, &second.lines).unwrap().label,
            "before line 140"
        );
        let replacement = file("@@ -0,0 +1 @@\n+short\n");
        let reset = page(&[&replacement], next);
        assert_eq!(reset.lines[1].location.as_ref().unwrap().label(), "+1");
    }

    #[test]
    fn more_lines_extend_the_page_and_a_selection_across_them() {
        let patch = file(&format!(
            "@@ -1,200 +1,200 @@\n{}",
            " context\n".repeat(200)
        ));
        let patches = [&patch];
        let (one, two) = (pages(&patches, 1), pages(&patches, 2));
        assert_eq!((one.lines.len(), two.lines.len()), (64, 128));
        let all = pages(&patches, 9);
        assert_eq!(all.lines.len(), 201);
        assert!(all.next.is_none());
        let select = |previous, index: usize| {
            let location = two.lines[index].location.as_ref().unwrap();
            Selection::select(
                previous,
                location.source(&patches).clone(),
                location.clone(),
            )
        };
        let selection = select(Some(select(None, 60)), 70);
        assert_eq!(
            selection.excerpt(&patches, &two.lines).unwrap().label,
            "before lines 60–70, after lines 60–70"
        );
    }

    #[test]
    fn a_file_opens_at_the_newest_change() {
        let first = file("@@ -1 +1 @@\n-a\n+b\n");
        let edited = file("--- a/f\n+++ b/f\n@@ -6,3 +10,3 @@\n keep\n-old\n+new\n tail\n");
        assert_eq!(first_changed_line(&[&first, &edited]), Some(11));
        let deleted = file("@@ -1,2 +0,0 @@\n-a\n-b\n");
        assert_eq!(first_changed_line(&[&deleted]), Some(1));
        assert_eq!(first_changed_line(&[&file("Binary files differ")]), None);
    }

    #[test]
    fn wrapped_rows_report_exact_partial_text_without_advancing_the_line() {
        let body = format!("@@ -0,0 +4,2 @@\n+{}\n+tail\n", "`".repeat(540));
        let patch = file(&body);
        let patches = [&patch];
        let page = page(&patches, Cursor::default());
        let line = page.lines[2].location.as_ref().unwrap();
        let selection = Selection::select(None, line.source(&patches).clone(), line.clone());
        let excerpt = selection.excerpt(&patches, &page.lines).unwrap();
        let text = ox_desk_core::mentions::attributed("", &[excerpt.context("src/cache.rs")]);
        assert_eq!(excerpt.label, "after line 4 (partial line)");
        assert!(text.contains(&format!("\n{}diff\n{}\n", "`".repeat(30), "`".repeat(29))));
        assert_eq!(page.lines[3].location.as_ref().unwrap().label(), "+5");
    }

    #[test]
    fn oversized_unicode_lines_and_all_subsequent_edits_stay_reachable() {
        let text = "🌍".repeat(12000);
        let first = FileChange::new("f", text.clone());
        let second = FileChange::new("f", "last line");
        let files = [&first, &second];
        let mut cursor = Cursor::default();
        let mut displayed = String::new();
        let mut pages = 0;
        loop {
            let page = page(&files, cursor);
            assert!(page.lines.len() <= 64 && page.lines.iter().all(|s| s.text.len() <= 512));
            displayed.extend(page.lines.into_iter().map(|line| line.text));
            pages += 1;
            let Some(next) = page.next else { break };
            cursor = next;
        }
        assert!(pages > 1);
        assert_eq!(displayed, format!("{text}last line"));
    }

    #[test]
    fn split_rows_align_removed_and_added_blocks_and_multi_hunk_notes_format_cleanly() {
        let raw = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn a() {\n-    old_one();\n+    new_one();\n }\n@@ -10,2 +10,3 @@\n-fn b() {}\n+fn b_v2() {\n+    run();\n+}\n";
        let f = FileChange::new("src/lib.rs", raw);
        let patches = [&f];
        let p = page(&patches, Cursor::default());
        let split = split_rows(&p.lines);
        // Header lines (---, +++, @@) + paired rows
        let pairs: Vec<_> = split
            .iter()
            .filter_map(|r| match r {
                SplitRow::Pair { left, right } => Some((left.as_ref(), right.as_ref())),
                _ => None,
            })
            .collect();
        // First hunk: context, (-old_one / +new_one), context
        assert_eq!(pairs[1].0.unwrap().kind, SplitKind::Removed);
        assert_eq!(pairs[1].1.unwrap().kind, SplitKind::Added);
        // Second hunk: (-fn b / +fn b_v2), (None / +run), (None / +})
        assert!(pairs[3].0.is_some() && pairs[3].1.is_some());
        assert!(pairs[4].0.is_none() && pairs[4].1.is_some());

        // Select hunk 1 and hunk 2 via `select_hunk`
        let h1 = select_hunk(&patches, &p.lines, 2)
            .unwrap()
            .excerpt(&patches, &p.lines)
            .unwrap();
        let h2 = select_hunk(&patches, &p.lines, 7)
            .unwrap()
            .excerpt(&patches, &p.lines)
            .unwrap();
        let chips = review_contexts(
            "src/lib.rs",
            Some("Branch main...feat/review"),
            &[h1, h2],
            "Guard the error return on both helpers.",
            ox_desk_core::mentions::MAX_QUEUE_DEPTH,
        );
        assert_eq!(chips.len(), 2);
        let formatted = ox_desk_core::mentions::attributed("", &chips);
        assert!(formatted.contains("### Diff · src/lib.rs:1-3"));
        assert!(formatted.contains("### Diff · src/lib.rs:10-12"));
        assert!(formatted.contains("[Branch main...feat/review] Range 1/2 ("));
        assert!(formatted.contains("[Branch main...feat/review] Range 2/2 ("));
        assert!(formatted.contains("Guard the error return on both helpers."));

        // When all 16 composer context slots are already full, `try_stage_review_contexts`
        // refuses cleanly with a notice so the inline review note is never silently discarded,
        // and stages the preserved note as soon as a slot is freed.
        let mut full_contexts: Vec<_> = (0..ox_desk_core::mentions::MAX_QUEUE_DEPTH)
            .map(
                |idx| ox_desk_core::mentions::ComposerContext::MessageQuote {
                    role: "Agent".into(),
                    excerpt: format!("existing-{idx}"),
                },
            )
            .collect();
        let typed_note = "Keep this carefully typed inline review note.";
        let err = try_stage_review_contexts(
            &mut full_contexts,
            "src/lib.rs",
            Some("Uncommitted"),
            std::slice::from_ref(&chips_excerpts(&patches, &p.lines)[0]),
            typed_note,
        );
        assert_eq!(err, Err(REVIEW_CONTEXT_FULL_NOTICE));
        assert_eq!(full_contexts.len(), ox_desk_core::mentions::MAX_QUEUE_DEPTH);

        full_contexts.pop();
        let ok = try_stage_review_contexts(
            &mut full_contexts,
            "src/lib.rs",
            Some("Uncommitted"),
            &chips_excerpts(&patches, &p.lines),
            typed_note,
        );
        assert_eq!(ok, Ok(1));
        assert_eq!(full_contexts.len(), ox_desk_core::mentions::MAX_QUEUE_DEPTH);
        let after_free = ox_desk_core::mentions::attributed("", &full_contexts[15..]);
        assert!(after_free.contains(typed_note));
    }

    fn chips_excerpts(patches: &[&FileChange], lines: &[Line]) -> [Excerpt; 2] {
        [
            select_hunk(patches, lines, 2)
                .unwrap()
                .excerpt(patches, lines)
                .unwrap(),
            select_hunk(patches, lines, 7)
                .unwrap()
                .excerpt(patches, lines)
                .unwrap(),
        ]
    }
}
