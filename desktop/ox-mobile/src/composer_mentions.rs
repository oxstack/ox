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
