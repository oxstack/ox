//! Which sessions the Activity screen draws, and in what order.
//!
//! The screen keeps the filter chips, the sort choice and the search box as
//! local state for the current catalog. This module is the pure part of that:
//! it decides whether a row belongs in a filter and how the list is ordered.
//! It compiles on the host so the rules are tested without a phone or a
//! window.
//!
//! The filter reads the host's signed `SessionView::status` and the catalog's
//! waiting set, the same two facts the web catalog filters on: "Running" is a
//! live turn that is not waiting on the user, and "Needs you" is a thread the
//! host lists in `request_threads`. "All" also lists the host's history, which
//! carries neither fact.
use ox_desk_core::host_protocol::Scope;

/// The filter chips, in the order the screen draws them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    Running,
    NeedsApproval,
}

impl Filter {
    pub(crate) const ALL: [Self; 3] = [Self::All, Self::Running, Self::NeedsApproval];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::NeedsApproval => "Needs you",
        }
    }

    /// A name a screen reader can read without seeing the other chips.
    pub(crate) const fn accessibility_label(self) -> &'static str {
        match self {
            Self::All => "Show all sessions",
            Self::Running => "Show running sessions",
            Self::NeedsApproval => "Show sessions that need you",
        }
    }

    /// Whether a session belongs in this filter. `status` is the host's signed
    /// row status and `waiting` the catalog's waiting set for that thread.
    pub(crate) fn keeps(self, status: &str, waiting: bool) -> bool {
        match self {
            Self::All => true,
            Self::Running => !waiting && status == "running",
            Self::NeedsApproval => waiting,
        }
    }
}

/// The sort chips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sort {
    /// Newest update first: the list's default order.
    #[default]
    Recent,
    Title,
}

impl Sort {
    pub(crate) const ALL: [Self; 2] = [Self::Recent, Self::Title];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Recent => "Recent first",
            Self::Title => "Title",
        }
    }

    /// A name a screen reader can read without seeing the other chip.
    pub(crate) const fn accessibility_label(self) -> &'static str {
        match self {
            Self::Recent => "Sort by most recently updated",
            Self::Title => "Sort by title",
        }
    }
}

/// One session the list can draw. Everything shown, including the status the
/// filter reads, comes from the host's signed row.
pub(crate) struct Row {
    pub(crate) scope: Scope,
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) project: String,
    pub(crate) route: String,
    pub(crate) status: String,
    pub(crate) updated_at: i64,
    pub(crate) waiting: bool,
}

/// Put `rows` in the chosen order. A title comparison ignores case, the way
/// the search box does, and ties fall back to the title as written and then
/// the session id, so the list never reshuffles between frames.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn order(rows: &mut [Row], sort: Sort) {
    rows.sort_by(|a, b| match sort {
        Sort::Recent => b
            .updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id)),
        Sort::Title => a
            .title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id)),
    });
}

/// How many waiting ids the "Needs you" filter can draw: the catalog
/// still lists the row and has not archived it. The filter visits only rows
/// in the catalog, so a waiting id with no visible row (stale, or from a
/// scope the host removed) is not counted either. Walks the host's waiting
/// set, which is small, instead of every session in the catalog.
pub(crate) fn visible_waiting<'a>(
    waiting: impl IntoIterator<Item = &'a str>,
    listed: impl Fn(&str) -> bool,
    archived: impl Fn(&str) -> bool,
) -> usize {
    waiting
        .into_iter()
        .filter(|id| listed(id) && !archived(id))
        .count()
}

/// What the list says when it has no row to draw. Only All lists history, so
/// only All depends on whether the history is `complete`.
pub(crate) fn empty_message(filter: Filter, searching: bool, complete: bool) -> &'static str {
    match (filter, searching) {
        (Filter::All, false) if !complete => "This host's earlier threads are not loaded.",
        (Filter::All, true) if !complete => {
            "No matches so far. This host's earlier threads are not loaded."
        }
        (Filter::All, false) => "No sessions on this host yet. Start one from Home.",
        (Filter::All, true) => "No sessions match this search.",
        (Filter::Running, false) => "No sessions are running right now.",
        (Filter::Running, true) => "No running sessions match this search.",
        (Filter::NeedsApproval, false) => "Nothing needs you right now.",
        (Filter::NeedsApproval, true) => "No sessions that need you match this search.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;
    use std::{collections::HashSet, path::PathBuf};

    fn row(id: &str, status: &str, updated_at: i64, waiting: bool) -> Row {
        Row {
            scope: Scope {
                project: PathBuf::from("/project"),
                route: Route::CODEX_SUBSCRIPTION,
            },
            id: id.into(),
            title: id.into(),
            project: "project".into(),
            route: "ChatGPT subscription".into(),
            status: status.into(),
            updated_at,
            waiting,
        }
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.id.as_str()).collect()
    }

    #[test]
    fn all_keeps_every_status() {
        assert!(Filter::All.keeps("running", false));
        assert!(Filter::All.keeps("idle", false));
        assert!(Filter::All.keeps("needs_input", true));
    }

    #[test]
    fn running_hides_a_thread_waiting_on_the_user() {
        assert!(Filter::Running.keeps("running", false));
        assert!(!Filter::Running.keeps("running", true));
        assert!(!Filter::Running.keeps("idle", false));
        assert!(!Filter::Running.keeps("needs_input", false));
    }

    #[test]
    fn needs_approval_follows_the_waiting_set() {
        assert!(Filter::NeedsApproval.keeps("running", true));
        assert!(Filter::NeedsApproval.keeps("needs_input", true));
        assert!(!Filter::NeedsApproval.keeps("running", false));
        assert!(!Filter::NeedsApproval.keeps("idle", false));
    }

    #[test]
    fn visible_waiting_counts_only_rows_the_filter_can_draw() {
        let sessions: HashSet<String> =
            ["waiting", "archived", "running"].map(str::to_owned).into();
        let waiting: HashSet<String> = ["waiting", "archived", "stale"].map(str::to_owned).into();
        let archived: HashSet<String> = ["archived"].map(str::to_owned).into();
        // The archived waiting row and the waiting id with no row are not
        // visible with the filter on, so neither is counted.
        assert_eq!(
            visible_waiting(
                waiting.iter().map(String::as_str),
                |id| sessions.contains(id),
                |id| archived.contains(id),
            ),
            1
        );
        assert_eq!(
            visible_waiting(
                waiting.iter().map(String::as_str),
                |id| sessions.contains(id),
                |_| false,
            ),
            2
        );
        assert_eq!(
            visible_waiting(
                waiting.iter().map(String::as_str),
                |_| false,
                |id| archived.contains(id),
            ),
            0
        );
    }

    #[test]
    fn recent_order_is_newest_first_and_breaks_ties_by_title() {
        let mut rows = vec![
            row("b", "running", 10, false),
            row("c", "running", 30, false),
            row("a", "running", 10, false),
        ];
        order(&mut rows, Sort::Recent);
        assert_eq!(ids(&rows), ["c", "a", "b"]);
    }

    #[test]
    fn title_order_ignores_case_and_breaks_ties_by_written_title() {
        let mut rows = vec![
            row("gamma", "running", 40, false),
            {
                let mut row = row("beta", "running", 10, false);
                row.title = "beta".into();
                row
            },
            {
                let mut row = row("alpha", "running", 20, false);
                row.title = "Alpha".into();
                row
            },
            {
                let mut row = row("delta", "running", 30, false);
                row.title = "ALPHA".into();
                row
            },
        ];
        order(&mut rows, Sort::Title);
        assert_eq!(ids(&rows), ["delta", "alpha", "beta", "gamma"]);
    }

    #[test]
    fn empty_message_names_an_applied_filter() {
        assert_eq!(
            empty_message(Filter::All, false, true),
            "No sessions on this host yet. Start one from Home."
        );
        assert_eq!(
            empty_message(Filter::All, true, true),
            "No sessions match this search."
        );
        assert_eq!(
            empty_message(Filter::Running, false, true),
            "No sessions are running right now."
        );
        assert_eq!(
            empty_message(Filter::Running, true, true),
            "No running sessions match this search."
        );
        assert_eq!(
            empty_message(Filter::NeedsApproval, false, true),
            "Nothing needs you right now."
        );
        assert_eq!(
            empty_message(Filter::NeedsApproval, true, true),
            "No sessions that need you match this search."
        );
        // Unread history never becomes a claim that nothing is there.
        assert_eq!(
            empty_message(Filter::All, false, false),
            "This host's earlier threads are not loaded."
        );
        assert_eq!(
            empty_message(Filter::All, true, false),
            "No matches so far. This host's earlier threads are not loaded."
        );
        assert_eq!(
            empty_message(Filter::Running, false, false),
            "No sessions are running right now."
        );
    }

    #[test]
    fn chips_have_a_visible_and_a_spoken_name() {
        let visible: Vec<_> = Filter::ALL.iter().map(|filter| filter.label()).collect();
        assert_eq!(visible, ["All", "Running", "Needs you"]);
        let spoken: Vec<_> = Filter::ALL
            .iter()
            .map(|filter| filter.accessibility_label())
            .collect();
        assert_eq!(
            spoken,
            [
                "Show all sessions",
                "Show running sessions",
                "Show sessions that need you",
            ]
        );
        let visible: Vec<_> = Sort::ALL.iter().map(|sort| sort.label()).collect();
        assert_eq!(visible, ["Recent first", "Title"]);
        let spoken: Vec<_> = Sort::ALL
            .iter()
            .map(|sort| sort.accessibility_label())
            .collect();
        assert_eq!(spoken, ["Sort by most recently updated", "Sort by title"]);
    }

    #[test]
    fn a_row_keeps_what_the_screen_draws() {
        let row = row("a", "running", 5, true);
        assert_eq!(row.scope.project, PathBuf::from("/project"));
        assert_eq!(row.project, "project");
        assert_eq!(row.route, "ChatGPT subscription");
        assert_eq!(row.status, "running");
        assert_eq!(row.updated_at, 5);
        assert!(row.waiting);
    }
}

/// Multi-word Activity search over a session's title, folder, defined-project
/// name and route/harness. Every whitespace-separated word must appear in at
/// least one field, case-insensitively.
pub(crate) fn activity_matches(
    needle: &str,
    fields: impl IntoIterator<Item = impl AsRef<str>>,
) -> bool {
    if needle.is_empty() {
        return true;
    }
    let fields: Vec<String> = fields
        .into_iter()
        .map(|field| field.as_ref().to_lowercase())
        .collect();
    needle.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        fields.iter().any(|field| field.contains(&word))
    })
}

#[cfg(test)]
mod search_tests {
    use super::activity_matches;

    #[test]
    fn activity_search_matches_project_names_and_harness_routes() {
        let fields = [
            "Fix the flaky test",
            "/work/studio",
            "Studio Builder",
            "Codex · subscription",
            "Codex",
        ];
        // A defined project's display name, which is not in the folder path.
        assert!(activity_matches("studio builder", fields));
        assert!(activity_matches("STUDIO flaky", fields));
        // The route label and the harness name.
        assert!(activity_matches("codex", fields));
        assert!(activity_matches("subscription", fields));
        assert!(!activity_matches("claude", fields));
        // Every word must match somewhere.
        assert!(!activity_matches("studio claude", fields));
    }
}
