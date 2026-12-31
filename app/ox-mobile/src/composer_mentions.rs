//! `@` file mentions in the phone composer.
//!
//! The host answers a fuzzy file search scoped to the open project. This module
//! only turns one answer into rows bound to the exact token under the caret and
//! inserts a chosen row over that token. It reads no files and sends nothing.

use std::{ops::Range, path::PathBuf};

/// The longest query the host accepts. A longer token asks for nothing.
pub(crate) const QUERY_LIMIT: usize = 512;
/// The row count the browser composer shows; the phone list scrolls the same
/// bounded answer.
pub(crate) const ROW_LIMIT: usize = 12;

/// The `@query` token the caret is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Active {
    /// Byte range of the token, including its `@`.
    pub(crate) range: Range<usize>,
    pub(crate) query: String,
}

/// One row of a host answer, bound to the query it answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Match {
    pub(crate) badge: &'static str,
    /// The host-projected project-relative path, shown and inserted as text.
    pub(crate) path: String,
    /// The exact query this row answers.
    pub(crate) query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inserted {
    pub(crate) text: String,
    pub(crate) caret: usize,
}

/// The mention token under `cursor`. A bare `@` is a query for every file.
pub(crate) fn active(text: &str, cursor: usize) -> Option<Active> {
    let range = ox_desk_core::mentions::token(text, cursor)?;
    let query = text.get(range.start + 1..range.end)?.to_owned();
    Some(Active { range, query })
}

/// Rows for one answer. Only UTF-8 paths can be shown and inserted; the host
/// already projected them relative to the project.
pub(crate) fn matches(active: &Active, paths: &[PathBuf], limit: usize) -> Vec<Match> {
    if active.query.len() > QUERY_LIMIT {
        return Vec::new();
    }
    paths
        .iter()
        .filter_map(|path| path.to_str())
        .take(limit)
        .map(|path| Match {
            badge: "FILE",
            path: path.to_owned(),
            query: active.query.clone(),
        })
        .collect()
}

/// The draft after choosing `path`, or `None` when the token under the cursor
/// no longer is the query the row answered. Only the token is replaced, so the
/// rest of the draft is untouched.
pub(crate) fn insert(text: &str, cursor: usize, query: &str, path: &str) -> Option<Inserted> {
    let active = active(text, cursor)?;
    if active.query != query {
        return None;
    }
    let tag = ox_desk_core::mentions::tag(path);
    let mut next = String::with_capacity(text.len() + tag.len() + 1);
    next.push_str(&text[..active.range.start]);
    next.push_str(&tag);
    next.push(' ');
    next.push_str(&text[active.range.end..]);
    let caret = active.range.start + tag.len() + 1;
    Some(Inserted { text: next, caret })
}

/// One file row as the UIKit editor applies it: the whole draft with the bound
/// token replaced, the UTF-16 caret the row was computed for, and the UTF-16
/// caret that belongs after the inserted tag. UIKit compares its own selection
/// with `caret` before it applies the row.
#[cfg(any(target_os = "ios", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MentionRow {
    pub(crate) text: String,
    pub(crate) caret: usize,
    pub(crate) caret_after: usize,
}

/// The row a tap in the middle of a draft would set. Both carets are UTF-16
/// offsets because that is what `UITextView` reports and accepts; the token is
/// still found with the UTF-8 byte `cursor` the rest of the store uses.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn mention_row(
    text: &str,
    cursor: usize,
    query: &str,
    path: &str,
) -> Option<MentionRow> {
    let inserted = insert(text, cursor, query, path)?;
    Some(MentionRow {
        caret: crate::composer_caret::utf16(text, cursor)?,
        caret_after: crate::composer_caret::utf16(&inserted.text, inserted.caret)?,
        text: inserted.text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_token_under_the_caret_is_a_mention() {
        let token = active("hi @src and", 6).expect("token");
        assert_eq!(token.range, 3..7);
        assert_eq!(token.query, "src");
        assert_eq!(active("a@b.com", 7), None);
        assert_eq!(active("hi @", 4).unwrap().query, "");
    }

    #[test]
    fn insert_replaces_only_the_bound_token() {
        let inserted = insert("look @src more", 9, "src", "src/lib.rs").expect("insert");
        assert_eq!(inserted.text, "look @src/lib.rs  more");
        assert_eq!(inserted.caret, 17);
        let empty = insert("@", 1, "", "src/lib.rs").expect("insert");
        assert_eq!(empty.text, "@src/lib.rs ");
        assert_eq!(empty.caret, 12);
    }

    #[test]
    fn a_changed_token_rejects_the_row() {
        assert_eq!(insert("look @sr", 8, "src", "src/lib.rs"), None);
        assert_eq!(insert("a@b.com", 7, "b.com", "src/lib.rs"), None);
    }

    #[test]
    fn paths_with_whitespace_are_quoted() {
        let inserted = insert("see @my", 7, "my", "my docs/a b.txt").expect("insert");
        assert_eq!(inserted.text, "see @\"my docs/a b.txt\" ");
        assert_eq!(inserted.caret, 23);
    }

    #[test]
    fn a_mid_draft_mention_keeps_the_suffix() {
        let inserted = insert("look @src more", 7, "src", "src/lib.rs").expect("insert");
        assert_eq!(inserted.text, "look @src/lib.rs  more");
        assert_eq!(inserted.caret, 17);
    }

    #[test]
    fn a_moved_caret_or_changed_token_rejects_the_row() {
        // The same query in the draft is not enough: the caret must still be
        // inside the token the row answered, not in another word.
        assert_eq!(insert("look @src more", 11, "src", "src/lib.rs"), None);
        assert_eq!(insert("look @src more", 5, "src", "src/lib.rs"), None);
        assert_eq!(insert("look @sr more", 9, "src", "src/lib.rs"), None);
    }

    #[test]
    fn a_mention_row_carries_utf16_carets_for_the_middle_of_a_draft() {
        let row = mention_row("look @src more", 7, "src", "src/lib.rs").expect("row");
        assert_eq!(row.text, "look @src/lib.rs  more");
        assert_eq!(row.caret, 7);
        assert_eq!(row.caret_after, 17);
    }

    #[test]
    fn an_emoji_before_the_token_keeps_both_offset_systems_in_step() {
        let text = "hi 🌱 @sr tail";
        // The token ends at byte 11, which is UTF-16 unit 9.
        let row = mention_row(text, 11, "sr", "src/lib.rs").expect("row");
        assert_eq!(row.text, "hi 🌱 @src/lib.rs  tail");
        assert_eq!(row.caret, 9);
        // The prefix before the new caret is "hi 🌱 @src/lib.rs ": 18 units.
        assert_eq!(row.caret_after, 18);
        assert_eq!(
            crate::composer_caret::caret(&row.text, row.caret_after, 0),
            Some(row.text.len() - " tail".len())
        );
    }

    #[test]
    fn a_combining_mark_before_the_token_is_preserved() {
        // "e" plus COMBINING ACUTE ACCENT, then the token.
        let text = "e\u{301} @x";
        let row = mention_row(text, 6, "x", "a.rs").expect("row");
        assert_eq!(row.text, "e\u{301} @a.rs ");
        assert_eq!(row.caret, 5);
        assert_eq!(row.caret_after, 9);
    }

    #[test]
    fn a_caret_in_plain_text_has_no_row() {
        assert_eq!(mention_row("look @src more", 3, "src", "src/lib.rs"), None);
    }

    #[test]
    fn rows_carry_the_exact_query_and_stay_bounded() {
        let token = active("open @src", 9).expect("token");
        let paths: Vec<PathBuf> = (0..20)
            .map(|n| PathBuf::from(format!("src/{n}.rs")))
            .collect();
        let rows = matches(&token, &paths, ROW_LIMIT);
        assert_eq!(rows.len(), ROW_LIMIT);
        assert!(rows.iter().all(|row| row.query == "src"));
        assert_eq!(rows[0].path, "src/0.rs");
    }

    #[test]
    fn an_overlong_query_has_no_rows() {
        let mut token = active("open @src", 9).expect("token");
        token.query = "x".repeat(QUERY_LIMIT + 1);
        let paths = vec![PathBuf::from("src/lib.rs")];
        assert!(matches(&token, &paths, ROW_LIMIT).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_not_offered() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let token = active("open @src", 9).expect("token");
        let paths = vec![
            PathBuf::from(OsStr::from_bytes(b"src/bad\xff.rs")),
            PathBuf::from("src/good.rs"),
        ];
        let rows = matches(&token, &paths, ROW_LIMIT);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "src/good.rs");
    }
}
