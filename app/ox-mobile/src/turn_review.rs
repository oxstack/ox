//! The phone's read-only turn review: which turn it belongs to, and which one
//! file's bounded page is open. The transcript stays the only source of paths
//! and patch text.

use crate::file_change::{self, PAGE_LINES, Page, VisibleLine, VisibleRange};
use ox_desk_core::{
    host_protocol::{GitDiffScope, Scope},
    transcript::{item::FileChange, review::Reviews},
};
use std::{fmt::Write as _, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ReviewScope {
    #[default]
    Turn,
    Uncommitted,
    Branch,
    Workers,
}

impl ReviewScope {
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Turn, "mobile-review-scope-turn", "Turn"),
        (
            Self::Uncommitted,
            "mobile-review-scope-uncommitted",
            "Uncommitted",
        ),
        (Self::Branch, "mobile-review-scope-branch", "Branch"),
        (Self::Workers, "mobile-review-scope-workers", "Workers"),
    ];
}

/// The exact host, scope, thread and turn an open review was opened for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Binding {
    pub scope: Scope,
    pub thread: String,
    pub origin: String,
    /// The file card pins its turn immediately. Tools can open before history arrives.
    pub turn: Option<String>,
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
        self.turn.as_deref().is_none_or(|turn| !turn.is_empty())
            && origin == self.origin
            && scope.is_some_and(|scope| {
                scope.project.as_os_str() == self.scope.project.as_os_str()
                    && scope.route == self.scope.route
            })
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyKind {
    Page,
    File,
    Line,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyFeedback {
    Copied(CopyKind),
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum LineSelection {
    #[default]
    Off,
    Picking,
    Selected(VisibleLine),
}

/// What the review screen is showing. Only one file patch is open at once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct State {
    pub binding: Binding,
    pub scope: ReviewScope,
    pub branch_base: Option<String>,
    pub worker_job: Option<String>,
    instance: Uuid,
    open: Option<OpenFile>,
    copy_feedback: Option<CopyFeedback>,
    /// Which copy the feedback belongs to, so only its own timer clears it.
    copy_stamp: Uuid,
    line_selection: LineSelection,
    range_anchor: Option<usize>,
    active_range: Option<VisibleRange>,
    staged_ranges: Vec<VisibleRange>,
}

impl State {
    pub(crate) fn new(binding: Binding) -> Self {
        Self {
            binding,
            scope: ReviewScope::Turn,
            branch_base: None,
            worker_job: None,
            instance: Uuid::new_v4(),
            open: None,
            copy_feedback: None,
            copy_stamp: Uuid::nil(),
            line_selection: LineSelection::Off,
            range_anchor: None,
            active_range: None,
            staged_ranges: Vec::new(),
        }
    }

    pub(crate) fn set_scope(&mut self, scope: ReviewScope) {
        if self.scope != scope {
            self.scope = scope;
            self.instance = Uuid::new_v4();
            self.open = None;
            self.copy_feedback = None;
            self.clear_ranges();
            self.line_selection = LineSelection::Off;
        }
    }

    pub(crate) fn git_diff_request(&self) -> Option<GitDiffScope> {
        match self.scope {
            ReviewScope::Turn => None,
            ReviewScope::Uncommitted => Some(GitDiffScope::Uncommitted),
            ReviewScope::Branch => Some(GitDiffScope::Branch {
                base: self.branch_base.clone(),
            }),
            ReviewScope::Workers => Some(GitDiffScope::WorkerResult {
                job_id: self.worker_job.clone(),
            }),
        }
    }

    /// Tools follows the newest substantive turn until there is a selection.
    /// File-card jumps and subsequent updates keep their selected turn.
    pub(crate) fn initial_turn<'a>(&self, reviews: &'a Reviews) -> Option<&'a str> {
        if self.binding.turn.is_some() {
            return None;
        }
        reviews.content_turns().next().map(|(_, id, _)| id)
    }

    pub(crate) fn select_turn(&mut self, turn: &str) {
        if self.binding.turn.as_deref() != Some(turn) {
            *self = Self::new(Binding {
                turn: Some(turn.to_owned()),
                ..self.binding.clone()
            });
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

    pub(crate) fn copied(&self, kind: CopyKind) -> bool {
        self.copy_feedback == Some(CopyFeedback::Copied(kind))
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn clear_copy_feedback(&mut self) {
        self.copy_feedback = None;
    }

    pub(crate) fn copy_failed(&self) -> bool {
        self.copy_feedback == Some(CopyFeedback::Failed)
    }

    /// Returns the stamp to pass to [`Self::expire_copy`].
    pub(crate) fn record_copy(&mut self, kind: CopyKind, succeeded: bool) -> Uuid {
        self.copy_feedback = Some(if succeeded {
            CopyFeedback::Copied(kind)
        } else {
            CopyFeedback::Failed
        });
        self.copy_stamp = Uuid::new_v4();
        self.copy_stamp
    }

    /// Put the button back after a successful copy. A failure stays until it
    /// is dismissed or tried again, and a later copy keeps its own time.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn expire_copy(&mut self, stamp: Uuid) {
        if self.copy_stamp == stamp && matches!(self.copy_feedback, Some(CopyFeedback::Copied(_))) {
            self.copy_feedback = None;
        }
    }

    pub(crate) fn picking_line(&self) -> bool {
        self.line_selection != LineSelection::Off
    }

    pub(crate) fn toggle_line_selection(&mut self) {
        if self.open.is_some() {
            self.line_selection = if self.picking_line() {
                LineSelection::Off
            } else {
                LineSelection::Picking
            };
            self.clear_ranges();
            self.copy_feedback = None;
        }
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn cancel_line_selection(&mut self) {
        self.line_selection = LineSelection::Off;
        self.clear_ranges();
        self.copy_feedback = None;
    }

    pub(crate) fn clear_ranges(&mut self) {
        self.range_anchor = None;
        self.active_range = None;
        self.staged_ranges.clear();
    }

    #[cfg(test)]
    pub(crate) fn select_line(&mut self, line: VisibleLine) {
        if self.picking_line() {
            self.line_selection = LineSelection::Selected(line);
            self.copy_feedback = None;
        }
    }

    /// Select or extend a contiguous line range within a hunk on `page`.
    pub(crate) fn select_row_on_page(&mut self, page: &Page, row: usize) {
        let Some(single) = page.visible_line(row) else {
            return;
        };
        if !self.picking_line() {
            return;
        }
        self.line_selection = LineSelection::Selected(single.clone());
        self.copy_feedback = None;
        let extended = self
            .range_anchor
            .and_then(|anchor| page.visible_range(anchor, row));
        if let Some(range) = extended {
            self.active_range = Some(range);
        } else {
            self.range_anchor = Some(row);
            self.active_range = page.visible_range(row, row).or_else(|| {
                Some(VisibleRange {
                    rows: single.rows.clone(),
                    hunk: 0,
                    text: single.text,
                    label: format!("row {}", single.rows.start + 1),
                    partial: single.partial,
                })
            });
        }
    }

    /// Select an entire `@@` hunk at `header_row` and enter inline review note mode.
    pub(crate) fn select_hunk_on_page(&mut self, page: &Page, header_row: usize) -> bool {
        let Some(range) = page.hunk_range(header_row) else {
            return false;
        };
        if let Some(first_line) = page.visible_line(range.rows.start) {
            self.line_selection = LineSelection::Selected(first_line);
        } else {
            self.line_selection = LineSelection::Picking;
        }
        self.range_anchor = Some(range.rows.start);
        self.active_range = Some(range);
        self.copy_feedback = None;
        true
    }

    /// Stage the currently selected range so the user can add another hunk/range to the same note.
    pub(crate) fn stage_active_range(&mut self) -> bool {
        let Some(range) = self.active_range.take() else {
            return false;
        };
        if !self.staged_ranges.contains(&range) {
            self.staged_ranges.push(range);
        }
        self.range_anchor = None;
        self.line_selection = LineSelection::Picking;
        true
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn has_active_range(&self, page: &Page) -> bool {
        self.active_range_on(page).is_some()
    }

    pub(crate) fn active_range_on(&self, page: &Page) -> Option<VisibleRange> {
        let range = self.active_range.as_ref()?;
        let shown: String = page
            .lines
            .get(range.rows.clone())?
            .iter()
            .enumerate()
            .map(|(idx, line)| {
                if idx > 0 && line.starts_line {
                    format!("\n{}", line.text)
                } else {
                    line.text.clone()
                }
            })
            .collect();
        (shown == range.text).then(|| range.clone())
    }

    pub(crate) fn combined_ranges(&self, page: &Page) -> Vec<VisibleRange> {
        let mut out = self.staged_ranges.clone();
        if let Some(active) = self.active_range_on(page)
            && !out.contains(&active)
        {
            out.push(active);
        } else if out.is_empty()
            && let Some(line) = self.selected_line(page)
        {
            out.push(VisibleRange {
                rows: line.rows.clone(),
                hunk: 0,
                text: line.text.clone(),
                label: format!("row {}", line.rows.start + 1),
                partial: line.partial,
            });
        }
        out
    }

    pub(crate) fn selected_line(&self, page: &Page) -> Option<&VisibleLine> {
        let LineSelection::Selected(line) = &self.line_selection else {
            return None;
        };
        (page.visible_line(line.rows.start).as_ref() == Some(line)).then_some(line)
    }

    pub(crate) fn copy_target(
        &self,
        path: &str,
        offset: usize,
        pairing: &str,
        credential: &str,
    ) -> CopyTarget {
        CopyTarget {
            binding: self.binding.clone(),
            instance: self.instance,
            path: path.to_owned(),
            offset,
            pairing: pairing.to_owned(),
            credential: credential.to_owned(),
        }
    }

    /// Open the file at its first page, or close it if it is already open.
    /// Opening another file closes the previous one.
    pub(crate) fn toggle(&mut self, path: &str) {
        self.copy_feedback = None;
        self.line_selection = LineSelection::Off;
        self.clear_ranges();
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
            self.copy_feedback = None;
            self.range_anchor = None;
            self.active_range = None;
            if self.picking_line() {
                self.line_selection = LineSelection::Picking;
            }
        }
    }
}

/// Format one or more selected Mobile diff ranges plus an optional review note into the composer draft.
pub(crate) fn format_review_note(
    mut draft: String,
    path: &str,
    scope_tag: Option<&str>,
    ranges: &[VisibleRange],
    note: &str,
) -> String {
    if ranges.is_empty() {
        return draft;
    }
    if !draft.is_empty() && !draft.ends_with("\n\n") {
        if !draft.ends_with('\n') {
            draft.push('\n');
        }
        draft.push('\n');
    }
    let trimmed_note = note.trim();
    let scope_suffix = scope_tag
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" [{s}]"))
        .unwrap_or_default();
    if ranges.len() == 1 {
        let r = &ranges[0];
        let fence = fence_for(&r.text);
        let _ = writeln!(
            draft,
            "Review note for {path:?}{scope_suffix} ({})",
            r.label
        );
        let _ = writeln!(draft, "{fence}diff");
        draft.push_str(&r.text);
        if !draft.ends_with('\n') {
            draft.push('\n');
        }
        let _ = writeln!(draft, "{fence}");
    } else {
        let _ = writeln!(
            draft,
            "Review note for {path:?}{scope_suffix} ({} ranges)",
            ranges.len()
        );
        for (idx, r) in ranges.iter().enumerate() {
            let fence = fence_for(&r.text);
            let _ = writeln!(draft, "Range {} ({}):", idx + 1, r.label);
            let _ = writeln!(draft, "{fence}diff");
            draft.push_str(&r.text);
            if !draft.ends_with('\n') {
                draft.push('\n');
            }
            let _ = writeln!(draft, "{fence}");
        }
    }
    if !trimmed_note.is_empty() {
        let _ = writeln!(draft, "{trimmed_note}");
    }
    draft.push('\n');
    draft
}

fn fence_for(excerpt: &str) -> String {
    "`".repeat(
        excerpt
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or_default()
            .saturating_add(1)
            .max(3),
    )
}

#[derive(Clone)]
pub(crate) struct CopyTarget {
    pub binding: Binding,
    instance: Uuid,
    path: String,
    pub offset: usize,
    pairing: String,
    credential: String,
}

impl CopyTarget {
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn path_str(&self) -> &str {
        &self.path
    }

    pub(crate) fn patches<'a>(
        &self,
        current: &State,
        pairing: &str,
        credential: &str,
        reviews: &'a Reviews,
    ) -> Option<Vec<&'a FileChange>> {
        if current.instance != self.instance
            || !current.matches_page(&self.binding, &self.path, self.offset)
            || self.pairing != pairing
            || self.credential != credential
        {
            return None;
        }
        changed_files(reviews, self.binding.turn.as_deref()?)?
            .into_iter()
            .find_map(|(path, patches)| (path == self.path).then_some(patches))
    }
}

/// Android writes text through Binder's shared buffer. This gives the UTF-16 text and parcel
/// metadata headroom below the 1 MB transaction limit.
pub(crate) const ANDROID_FILE_COPY_BYTES: usize = 256 * 1024;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) const FILE_COPY_LIMIT: Option<usize> = if cfg!(target_os = "android") {
    Some(ANDROID_FILE_COPY_BYTES)
} else {
    None
};

#[cfg(target_os = "ios")]
pub(crate) fn write_clipboard(text: &str) -> bool {
    unsafe extern "C" {
        fn ox_ios_copy_patch(text: *const u8, length: usize) -> bool;
    }
    // The bridge copies exactly this slice into an ARC-owned NSString before returning.
    unsafe { ox_ios_copy_patch(text.as_ptr(), text.len()) }
}

#[cfg(target_os = "android")]
pub(crate) fn write_clipboard(text: &str) -> bool {
    use gpui_mobile::android::jni as bridge;
    use jni::objects::JValue;

    if text.is_empty() || text.len() > ANDROID_FILE_COPY_BYTES {
        return false;
    }
    // The packaged helper returns normally if ClipboardManager is absent.
    // Check availability without reading the user's clipboard.
    let available = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let name = env
            .new_string("clipboard")
            .map_err(|error| error.to_string())?;
        let service = env
            .call_method(
                &activity,
                jni::jni_str!("getSystemService"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&name)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
        Ok(!service.is_null())
    })
    .unwrap_or(false);
    available && gpui_mobile::packages::clipboard::set_text(text).is_ok()
}

pub(crate) fn whole_file_patch<'a>(
    patches: &[&'a FileChange],
    max_bytes: Option<usize>,
) -> Option<&'a Arc<str>> {
    let [patch] = patches else {
        return None;
    };
    let diff = &patch.diff;
    (max_bytes.is_none_or(|max| diff.len() <= max) && file_change::has_text(diff)).then_some(diff)
}

/// The last display page still belongs to a multi-page patch. A new projection can
/// shorten the file while a later page is showing, so an empty later page needs a recheck.
pub(crate) fn file_spans_pages(diff: &str, page: &Page, offset: usize) -> bool {
    page.more
        || (offset >= PAGE_LINES
            && (!page.lines.is_empty() || file_change::page([diff], 0, PAGE_LINES).more))
}

pub(crate) struct Neighbors<'a> {
    pub ordinal: usize,
    pub older: Option<&'a str>,
    pub newer: Option<&'a str>,
}

pub(crate) fn neighbors<'a>(reviews: &'a Reviews, selected: &str) -> Option<Neighbors<'a>> {
    let mut turns = reviews.content_turns();
    let mut newer = None;
    while let Some((ordinal, id, _)) = turns.next() {
        if id == selected {
            return Some(Neighbors {
                ordinal,
                older: turns.next().map(|(_, id, _)| id),
                newer,
            });
        }
        newer = Some(id);
    }
    None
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

/// Added and removed line counts over every diff of one file card.
#[allow(dead_code)]
pub(crate) fn diff_stats<'a>(diffs: impl IntoIterator<Item = &'a str>) -> (usize, usize) {
    let (mut added, mut removed) = (0, 0);
    for line in diffs.into_iter().flat_map(str::lines) {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

/// The compact `+N −M` label shown on a turn-review file card.
#[allow(dead_code)]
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
            turn: Some("turn-1".into()),
        }
    }

    #[test]
    fn tools_waits_for_content_and_navigation_skips_conversation_only_turns() {
        let plain = json!({"aggregate":null, "items":[], "steps":[], "plan_text":""});
        let mut plan = plain.clone();
        plan["plan_text"] = json!("Stage the rollout.");
        let mut file = plain.clone();
        file["aggregate"] = json!([{"path":"src/app.rs", "diff":"+line"}]);
        let recent: Reviews = serde_json::from_value(json!({
            "order":["chat3","plan","chat2","file","chat1"],
            "turns":{"chat3":plain, "plan":plan, "chat2":plain, "file":file, "chat1":plain}
        }))
        .unwrap();
        let mut tools = State::new(Binding {
            turn: None,
            ..binding()
        });
        assert_eq!(tools.initial_turn(&Reviews::default()), None);
        let latest = tools.initial_turn(&recent).unwrap();
        assert_eq!(latest, "plan");
        tools.select_turn(latest);
        let nav = neighbors(&recent, latest).unwrap();
        assert_eq!((nav.ordinal, nav.older, nav.newer), (4, Some("file"), None));
        tools.select_turn(nav.older.unwrap());
        assert_eq!(tools.initial_turn(&recent), None);
        let nav = neighbors(&recent, tools.binding.turn.as_deref().unwrap()).unwrap();
        assert_eq!((nav.ordinal, nav.older, nav.newer), (2, None, Some("plan")));
        assert!(neighbors(&recent, "chat2").is_none());
        // The next history page precedes every loaded turn. Keep the selection by
        // ID, update its loaded ordinal and make the newly arrived review reachable.
        let older_page: Reviews = serde_json::from_value(json!({
            "order":["chat3","plan","chat2","file","chat1","older-plan"],
            "turns":{"chat3":plain, "plan":plan, "chat2":plain, "file":file, "chat1":plain, "older-plan":plan}
        })).unwrap();
        assert_eq!(tools.initial_turn(&older_page), None);
        let nav = neighbors(&older_page, tools.binding.turn.as_deref().unwrap()).unwrap();
        assert_eq!(
            (nav.ordinal, nav.older, nav.newer),
            (3, Some("older-plan"), Some("plan"))
        );
        let pinned = State::new(Binding {
            turn: Some("file".into()),
            ..binding()
        });
        assert_eq!(pinned.initial_turn(&recent), None);
    }

    #[test]
    fn changing_turns_clears_open_files_and_invalidates_previous_copy_targets() {
        let mut state = State::new(binding());
        state.toggle("src/a.rs");
        state.toggle_line_selection();
        state.record_copy(CopyKind::Page, true);
        let previous = state.copy_target("src/a.rs", 0, "pair", "key");
        state.select_turn("plan");
        assert_eq!(state.shown("src/a.rs"), None);
        assert!(!state.picking_line() && !state.copied(CopyKind::Page));
        state.select_turn("turn-1");
        state.toggle("src/a.rs");
        let current = state.copy_target("src/a.rs", 0, "pair", "key");
        assert_eq!(current.binding, previous.binding);
        assert_ne!(current.instance, previous.instance);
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
        assert!(!binding.is_current(
            Some(&Scope {
                project: "/synthetic/project/.".into(),
                ..scope()
            }),
            Some("thread-a"),
            "https://host.example",
        ));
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
        state.record_copy(CopyKind::Page, true);
        assert!(state.copied(CopyKind::Page));
        assert!(!state.copied(CopyKind::File));
        state.record_copy(CopyKind::File, true);
        assert!(state.copied(CopyKind::File));
        assert!(!state.copied(CopyKind::Page));
        state.set_offset("src/a.rs", 64);
        assert!(!state.matches_page(&binding, "src/a.rs", 0));
        assert!(!state.copied(CopyKind::File));
        assert!(!state.copied(CopyKind::Page));
        assert!(state.matches_page(&binding, "src/a.rs", 64));
        let other_turn = Binding {
            turn: Some("turn-2".into()),
            ..binding.clone()
        };
        assert!(!state.matches_page(&other_turn, "src/a.rs", 64));
        state.record_copy(CopyKind::File, true);
        state.toggle("src/b.rs");
        assert!(!state.matches_page(&binding, "src/a.rs", 64));
        assert!(!state.copied(CopyKind::File));
    }

    #[test]
    fn selection_requires_its_mode_current_page_bytes_and_open_file() {
        let mut state = State::new(binding());
        let original = file_change::page(["+before\n-next\n"], 0, PAGE_LINES);
        let changed = file_change::page(["+after\n-next\n"], 0, PAGE_LINES);
        let line = original.visible_line(0).unwrap();
        state.toggle("src/a.rs");
        state.select_line(line.clone());
        assert!(state.selected_line(&original).is_none());

        state.toggle_line_selection();
        state.select_line(line.clone());
        assert_eq!(state.selected_line(&original), Some(&line));
        assert!(state.selected_line(&changed).is_none());
        state.record_copy(CopyKind::Line, true);
        assert!(state.copied(CopyKind::Line));
        assert!(!state.copied(CopyKind::Page));

        state.set_offset("src/a.rs", PAGE_LINES);
        assert!(state.picking_line());
        assert!(state.selected_line(&original).is_none());
        assert!(!state.copied(CopyKind::Line));
        state.toggle("src/b.rs");
        assert!(!state.picking_line());
    }

    #[test]
    fn a_failed_system_write_replaces_success_and_can_be_retried() {
        let mut state = State::new(binding());
        state.toggle("src/a.rs");
        state.record_copy(CopyKind::Page, true);
        state.record_copy(CopyKind::File, false);
        assert!(state.copy_failed());
        assert!(!state.copied(CopyKind::Page));
        assert!(!state.copied(CopyKind::File));
        state.record_copy(CopyKind::File, true);
        assert!(!state.copy_failed());
        assert!(state.copied(CopyKind::File));
        state.record_copy(CopyKind::Page, false);
        state.set_offset("src/a.rs", PAGE_LINES);
        assert!(!state.copy_failed());
    }

    #[test]
    fn whole_file_copy_keeps_raw_utf8_line_endings_and_requires_one_record() {
        let raw = format!(
            "@@ -0,0 +1 @@\r\n{}é final\r\n",
            "+a\r\n".repeat(PAGE_LINES)
        );
        let patch = FileChange::new("src/a.rs", raw.as_str());
        let first = file_change::page([raw.as_str()], 0, PAGE_LINES);
        let last = file_change::page([raw.as_str()], PAGE_LINES, PAGE_LINES);
        assert!(file_spans_pages(&raw, &first, 0));
        assert!(!last.more);
        assert!(file_spans_pages(&raw, &last, PAGE_LINES));
        assert_eq!(
            whole_file_patch(&[&patch], None).unwrap().as_bytes(),
            raw.as_bytes()
        );
        let empty_record = FileChange::new(patch.path.clone(), "");
        assert!(whole_file_patch(&[&patch, &empty_record], None).is_none());
        assert!(whole_file_patch(&[&empty_record], None).is_none());
        assert!(whole_file_patch(&[], None).is_none());

        let shortened = "+one\r\n";
        let stale_page = file_change::page([shortened], PAGE_LINES, PAGE_LINES);
        assert!(!file_spans_pages(shortened, &stale_page, PAGE_LINES));
        let exact_page = "+a\n".repeat(PAGE_LINES);
        assert!(!file_spans_pages(
            &exact_page,
            &file_change::page([exact_page.as_str()], 0, PAGE_LINES),
            0
        ));
    }

    #[test]
    fn android_whole_patch_limit_is_inclusive_and_counts_utf8_bytes() {
        let boundary = "é".repeat(ANDROID_FILE_COPY_BYTES / 2);
        let patch = FileChange::new("src/a.rs", boundary.as_str());
        assert!(whole_file_patch(&[&patch], Some(ANDROID_FILE_COPY_BYTES)).is_some());
        let excess = FileChange::new(patch.path.clone(), format!("{boundary}\n"));
        assert!(whole_file_patch(&[&excess], Some(ANDROID_FILE_COPY_BYTES)).is_none());
        assert!(whole_file_patch(&[&excess], None).is_some());
    }

    #[test]
    fn clipboard_rechecks_the_current_review_pairing_open_page_and_payload() {
        let binding = binding();
        let mut state = State::new(binding.clone());
        state.toggle("src/a.rs");
        let target = state.copy_target("src/a.rs", 0, "pair-slot", "credential");
        let reviews = |diff| -> Reviews {
            serde_json::from_value(json!({
                "order": ["turn-1"],
                "turns": {"turn-1": {
                    "aggregate": [{"path":"src/a.rs", "diff":diff}], "items":[],
                    "steps":[], "plan_text":""
                }}
            }))
            .unwrap()
        };
        let rendered = "+first\r\n";
        let same = reviews(rendered);
        let patches = target
            .patches(&state, "pair-slot", "credential", &same)
            .unwrap();
        assert_eq!(whole_file_patch(&patches, None).unwrap().as_ref(), rendered);
        let updated = reviews("+first\n");
        let patches = target
            .patches(&state, "pair-slot", "credential", &updated)
            .unwrap();
        assert_ne!(whole_file_patch(&patches, None).unwrap().as_ref(), rendered);
        assert!(
            target
                .patches(&state, "other-slot", "credential", &same)
                .is_none()
        );
        assert!(
            target
                .patches(&state, "pair-slot", "rotated-credential", &same)
                .is_none()
        );
        let mut reopened = State::new(binding);
        reopened.toggle("src/a.rs");
        assert!(
            target
                .patches(&reopened, "pair-slot", "credential", &same)
                .is_none()
        );
        state.set_offset("src/a.rs", PAGE_LINES);
        assert!(
            target
                .patches(&state, "pair-slot", "credential", &same)
                .is_none()
        );
        state.toggle("src/b.rs");
        assert!(
            target
                .patches(&state, "pair-slot", "credential", &same)
                .is_none()
        );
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

    #[test]
    fn turn_review_file_cards_count_added_and_removed_lines() {
        let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,3 @@\n-old\n+new\n+more\n context";
        assert_eq!(diff_stats([diff]), (2, 1));
        assert_eq!(diff_stats(["", "+x", "-y", "-z"]), (1, 2));
    }

    #[test]
    fn scope_switching_and_multi_hunk_mobile_review_notes_format_cleanly() {
        let mut state = State::new(binding());
        assert_eq!(state.git_diff_request(), None);
        state.set_scope(ReviewScope::Branch);
        assert_eq!(
            state.git_diff_request(),
            Some(GitDiffScope::Branch { base: None })
        );
        state.branch_base = Some("origin/main".into());
        assert_eq!(
            state.git_diff_request(),
            Some(GitDiffScope::Branch {
                base: Some("origin/main".into())
            })
        );

        let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,2 +10,2 @@\n-old_a\n+new_a\n@@ -30,1 +30,2 @@\n+added_b1\n+added_b2\n";
        let page = file_change::page([diff], 0, PAGE_LINES);
        state.toggle("src/a.rs");
        assert!(state.select_hunk_on_page(&page, 2));
        assert!(state.stage_active_range());
        state.select_row_on_page(&page, 6);
        state.select_row_on_page(&page, 7);
        let combined = state.combined_ranges(&page);
        assert_eq!(combined.len(), 2);
        let formatted = format_review_note(
            "Existing draft".into(),
            "src/a.rs",
            Some("Branch origin/main...HEAD"),
            &combined,
            "Verify error path on mobile.",
        );
        assert!(
            formatted
                .contains("Review note for \"src/a.rs\" [Branch origin/main...HEAD] (2 ranges)")
        );
        assert!(formatted.contains("before line 10, after line 10"));
        assert!(formatted.contains("after lines 30-31"));
        assert!(formatted.contains("Verify error path on mobile."));
    }
}
