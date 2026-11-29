//! The phone's read-only turn review: which turn it belongs to, and which one
//! file's bounded page is open. The transcript stays the only source of paths
//! and patch text.

use ox_desk_core::{
    host_protocol::Scope,
    transcript::{item::FileChange, review::Reviews},
};

/// The exact host, scope, thread and turn an open review was opened for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Binding {
    pub scope: Scope,
    pub thread: String,
    pub origin: String,
    pub turn: String,
}

impl Binding {
    /// Whether the phone still shows the conversation this review belongs to.
    /// The turn is part of the binding and is used to read its projection.
    pub(crate) fn is_current(
        &self,
        scope: Option<&Scope>,
        thread: Option<&str>,
        origin: &str,
    ) -> bool {
        !self.turn.is_empty()
            && origin == self.origin
            && scope == Some(&self.scope)
            && thread == Some(self.thread.as_str())
    }
}

/// One file row in the turn review. `offset` counts display rows already kept
/// out of the bounded page, so a later page continues the same patch.
#[derive(Clone, Debug, Eq, PartialEq)]
struct OpenFile {
    path: String,
    offset: usize,
}

/// What the review screen is showing. Only one file patch is open at once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct State {
    pub binding: Binding,
    open: Option<OpenFile>,
    page_copied: bool,
}

impl State {
    pub(crate) fn new(binding: Binding) -> Self {
        Self {
            binding,
            open: None,
            page_copied: false,
        }
    }

    pub(crate) fn shown(&self, path: &str) -> Option<usize> {
        self.open
            .as_ref()
            .filter(|open| open.path == path)
            .map(|open| open.offset)
    }

    pub(crate) fn matches_page(&self, binding: &Binding, path: &str, offset: usize) -> bool {
        self.binding == *binding && self.shown(path) == Some(offset)
    }

    pub(crate) fn page_copied(&self) -> bool {
        self.page_copied
    }

    pub(crate) fn mark_page_copied(&mut self) {
        self.page_copied = true;
    }

    /// Open the file at its first page, or close it if it is already open.
    /// Opening another file closes the previous one.
    pub(crate) fn toggle(&mut self, path: &str) {
        self.page_copied = false;
        if self.open.as_ref().is_some_and(|open| open.path == path) {
            self.open = None;
        } else {
            self.open = Some(OpenFile {
                path: path.to_owned(),
                offset: 0,
            });
        }
    }

    /// Move only the file that is open and still matches `path`.
    pub(crate) fn set_offset(&mut self, path: &str, offset: usize) {
        if let Some(open) = self.open.as_mut().filter(|open| open.path == path) {
            open.offset = offset;
            self.page_copied = false;
        }
    }
}

/// The changed files already projected for this turn by `ox_desk_core`.
/// A missing projection is `None`, not an empty file list: the screen can say
/// that the patch has not arrived yet, and a later render picks it up.
pub(crate) fn changed_files<'a>(
    reviews: &'a Reviews,
    turn: &str,
) -> Option<Vec<(&'a str, Vec<&'a FileChange>)>> {
    reviews.get(turn).map(|review| review.file_groups())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Runtime;
    use serde_json::json;
    use std::path::PathBuf;

    fn scope() -> Scope {
        Scope {
            project: PathBuf::from("/synthetic/project"),
            route: Runtime::Codex.route(None),
        }
    }

    fn binding() -> Binding {
        Binding {
            scope: scope(),
            thread: "thread-a".into(),
            origin: "https://host.example".into(),
            turn: "turn-1".into(),
        }
    }

    #[test]
    fn a_review_only_matches_its_origin_scope_and_thread() {
        let binding = binding();
        assert!(binding.is_current(Some(&scope()), Some("thread-a"), "https://host.example"));
        assert!(!binding.is_current(Some(&scope()), Some("thread-b"), "https://host.example"));
        assert!(!binding.is_current(Some(&scope()), Some("thread-a"), "https://other.example"));
        assert!(!binding.is_current(
            Some(&Scope {
                project: PathBuf::from("/other/project"),
                route: scope().route,
            }),
            Some("thread-a"),
            "https://host.example"
        ));
        assert!(!binding.is_current(None, Some("thread-a"), "https://host.example"));
    }

    #[test]
    fn one_file_is_open_and_paging_only_moves_that_file() {
        let mut state = State::new(binding());
        assert_eq!(state.shown("src/a.rs"), None);
        state.toggle("src/a.rs");
        assert_eq!(state.shown("src/a.rs"), Some(0));
        state.set_offset("src/a.rs", 64);
        assert_eq!(state.shown("src/a.rs"), Some(64));

        state.toggle("docs/b.md");
        assert_eq!(state.shown("src/a.rs"), None);
        assert_eq!(state.shown("docs/b.md"), Some(0));

        state.set_offset("src/a.rs", 128);
        assert_eq!(
            state.shown("docs/b.md"),
            Some(0),
            "a page control for a closed file changes nothing"
        );

        state.toggle("docs/b.md");
        assert_eq!(state.shown("docs/b.md"), None);
    }

    #[test]
    fn copy_control_only_matches_its_turn_file_and_page() {
        let binding = binding();
        let mut state = State::new(binding.clone());
        state.toggle("src/a.rs");
        assert!(state.matches_page(&binding, "src/a.rs", 0));
        state.mark_page_copied();
        assert!(state.page_copied());
        state.set_offset("src/a.rs", 64);
        assert!(!state.matches_page(&binding, "src/a.rs", 0));
        assert!(!state.page_copied());
        assert!(state.matches_page(&binding, "src/a.rs", 64));
        let other_turn = Binding {
            turn: "turn-2".into(),
            ..binding.clone()
        };
        assert!(!state.matches_page(&other_turn, "src/a.rs", 64));
        state.toggle("src/b.rs");
        assert!(!state.matches_page(&binding, "src/a.rs", 64));
    }

    #[test]
    fn a_projection_that_arrives_late_lists_the_same_changed_files() {
        let before = Reviews::default();
        assert!(changed_files(&before, "turn-1").is_none());

        let late: Reviews = serde_json::from_value(json!({
            "order": ["turn-1"],
            "turns": {
                "turn-1": {
                    "aggregate": null,
                    "items": [
                        ["edit-1", [
                            {"path": "src/a.rs", "diff": "@@ -1 +1 @@\n-old\n+new\n"},
                            {"path": "docs/b.md", "diff": ""}
                        ]]
                    ],
                    "explanation": null,
                    "steps": [],
                    "plan_text": ""
                }
            }
        }))
        .unwrap();
        let files = changed_files(&late, "turn-1").unwrap();
        assert_eq!(
            files.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
            ["src/a.rs", "docs/b.md"]
        );
        assert_eq!(
            files[0]
                .1
                .iter()
                .map(|patch| patch.diff.as_ref())
                .collect::<Vec<_>>(),
            ["@@ -1 +1 @@\n-old\n+new\n"]
        );
        assert!(files[1].1.iter().all(|patch| patch.diff.is_empty()));
        assert!(changed_files(&late, "turn-2").is_none());
    }
}
