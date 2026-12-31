//! The phone's read-only turn review: which turn it belongs to, and which one
//! file's bounded page is open. The transcript stays the only source of paths
//! and patch text.

use crate::file_change::{self, PAGE_LINES, Page, VisibleLine, VisibleRange};
use ox_desk_core::{
    host_protocol::{GitDiffScope, Scope},
    transcript::{item::FileChange, review::Reviews},
};
use sha2::{Digest as _, Sha256};
use std::{collections::VecDeque, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ScopeIdentity {
    Turn(String),
    Checkpoint(String),
    Uncommitted,
    Branch(Option<String>),
    Workers(Option<String>),
}

/// Exact `(host, project, route, thread, scope, file, patch_stamp)` identity for a Mobile
/// inline review note and its staged hunk/line ranges.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ReviewNoteKey {
    pub host: String,
    pub project: std::path::PathBuf,
    pub route: ox_desk_core::runtime::Route,
    pub thread: String,
    pub scope: ScopeIdentity,
    pub file: String,
    pub patch_stamp: [u8; 32],
}

impl ReviewNoteKey {
    pub(crate) fn same_slot_ignoring_stamp(&self, other: &Self) -> bool {
        self.host == other.host
            && self.project == other.project
            && self.route == other.route
            && self.thread == other.thread
            && self.scope == other.scope
            && self.file == other.file
    }
}

pub(crate) fn compute_patch_stamp(patches: &[&FileChange]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update((patches.len() as u64).to_le_bytes());
    for patch in patches {
        hasher.update((patch.path.len() as u64).to_le_bytes());
        hasher.update(patch.path.as_bytes());
        hasher.update((patch.diff.len() as u64).to_le_bytes());
        hasher.update(patch.diff.as_bytes());
    }
    hasher.finalize().into()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StagedRange {
    pub page_offset: usize,
    pub range: VisibleRange,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SavedReviewNote {
    pub text: String,
    pub staged: Vec<StagedRange>,
}

const MAX_SAVED_REVIEW_NOTES: usize = 32;

/// Bounded per-identity stash so switching files, turns, scopes, or returning from
/// conversation preserves unsubmitted review notes without ever leaking across files
/// or surviving a changed file patch stamp.
#[derive(Clone, Debug, Default)]
pub(crate) struct NoteDrafts {
    entries: VecDeque<(ReviewNoteKey, SavedReviewNote)>,
}

impl NoteDrafts {
    pub(crate) fn save(&mut self, key: ReviewNoteKey, note: SavedReviewNote) {
        self.entries
            .retain(|(k, _)| !k.same_slot_ignoring_stamp(&key));
        if note.text.trim().is_empty() && note.staged.is_empty() {
            return;
        }
        if self.entries.len() >= MAX_SAVED_REVIEW_NOTES {
            self.entries.pop_front();
        }
        self.entries.push_back((key, note));
    }

    pub(crate) fn get(&self, key: &ReviewNoteKey) -> Option<&SavedReviewNote> {
        self.entries
            .iter()
            .find_map(|(k, v)| (k == key).then_some(v))
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn remove(&mut self, key: &ReviewNoteKey) {
        self.entries.retain(|(k, _)| k != key);
    }

    /// Drop any cached note for the same `(host, thread, scope, file)` whose `patch_stamp`
    /// no longer matches `current_key.patch_stamp`.
    pub(crate) fn prune_superseded(&mut self, current_key: &ReviewNoteKey) {
        self.entries.retain(|(k, _)| {
            !k.same_slot_ignoring_stamp(current_key) || k.patch_stamp == current_key.patch_stamp
        });
    }
}

fn page_rows_match_text(page: &Page, range: &VisibleRange) -> bool {
    let Some(slice) = page.lines.get(range.rows.clone()) else {
        return false;
    };
    let shown: String = slice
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
    shown == range.text
}

/// Revalidate a staged range against the live `patches` at its original `page_offset`.
pub(crate) fn range_matches_patches(staged: &StagedRange, patches: &[&FileChange]) -> bool {
    let page = file_change::page(
        patches.iter().map(|fc| fc.diff.as_ref()),
        staged.page_offset,
        PAGE_LINES,
    );
    page_rows_match_text(&page, &staged.range)
}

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
    pub checkpoint: Option<String>,
    pub restore_target: Option<(String, String)>,
    pub inspecting: bool,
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
    staged_ranges: Vec<StagedRange>,
    note_key: Option<ReviewNoteKey>,
}

impl State {
    pub(crate) fn new(binding: Binding) -> Self {
        Self {
            binding,
            scope: ReviewScope::Turn,
            checkpoint: None,
            restore_target: None,
            inspecting: false,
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
            note_key: None,
        }
    }

    pub(crate) fn select_checkpoint(&mut self, turn: Option<String>) {
        self.restore_target = None;
        self.checkpoint = turn;
    }

    pub(crate) fn set_scope(&mut self, scope: ReviewScope) {
        self.restore_target = None;
        self.inspecting = false;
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
            ReviewScope::Uncommitted if self.inspecting => self
                .checkpoint
                .clone()
                .map(|turn| GitDiffScope::Checkpoint { turn }),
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

    pub(crate) fn scope_identity(
        &self,
        resolved_base: Option<&str>,
        selected_worker: Option<&str>,
    ) -> Option<ScopeIdentity> {
        match self.scope {
            ReviewScope::Turn => self.binding.turn.clone().map(ScopeIdentity::Turn),
            ReviewScope::Uncommitted if self.inspecting => {
                self.checkpoint.clone().map(ScopeIdentity::Checkpoint)
            }
            ReviewScope::Uncommitted => Some(ScopeIdentity::Uncommitted),
            ReviewScope::Branch => Some(ScopeIdentity::Branch(
                self.branch_base
                    .clone()
                    .or_else(|| resolved_base.map(str::to_owned)),
            )),
            ReviewScope::Workers => Some(ScopeIdentity::Workers(
                self.worker_job
                    .clone()
                    .or_else(|| selected_worker.map(str::to_owned)),
            )),
        }
    }

    pub(crate) fn note_key_for(
        &self,
        host_key: &str,
        file: &str,
        patches: &[&FileChange],
        resolved_base: Option<&str>,
        selected_worker: Option<&str>,
    ) -> Option<ReviewNoteKey> {
        Some(ReviewNoteKey {
            host: host_key.to_owned(),
            project: self.binding.scope.project.clone(),
            route: self.binding.scope.route.clone(),
            thread: self.binding.thread.clone(),
            scope: self.scope_identity(resolved_base, selected_worker)?,
            file: file.to_owned(),
            patch_stamp: compute_patch_stamp(patches),
        })
    }

    pub(crate) fn active_note_key(&self) -> Option<&ReviewNoteKey> {
        self.note_key.as_ref()
    }

    pub(crate) fn staged_ranges(&self) -> &[StagedRange] {
        &self.staged_ranges
    }

    pub(crate) fn bind_note_key(&mut self, key: ReviewNoteKey) {
        if self.note_key.as_ref() != Some(&key) {
            self.clear_ranges();
            self.note_key = Some(key);
        }
    }

    pub(crate) fn restore_saved_note(&mut self, key: ReviewNoteKey, saved: &SavedReviewNote) {
        self.note_key = Some(key);
        self.range_anchor = None;
        self.active_range = None;
        self.staged_ranges = saved.staged.clone();
        self.line_selection = LineSelection::Picking;
        self.copy_feedback = None;
    }

    pub(crate) fn toggle_line_selection(&mut self, key: ReviewNoteKey) {
        if self.open.is_some() {
            if self.picking_line() && self.note_key.as_ref() == Some(&key) {
                self.cancel_line_selection();
            } else {
                self.line_selection = LineSelection::Picking;
                self.clear_ranges();
                self.note_key = Some(key);
                self.copy_feedback = None;
            }
        }
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn cancel_line_selection(&mut self) {
        self.line_selection = LineSelection::Off;
        self.clear_ranges();
        self.note_key = None;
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
                let src = page.lines.get(single.rows.start).and_then(|l| l.source);
                Some(VisibleRange {
                    rows: single.rows.clone(),
                    hunk: 0,
                    start_line: src,
                    end_line: src,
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
        let Some(page_offset) = self.open.as_ref().map(|o| o.offset) else {
            return false;
        };
        let Some(range) = self.active_range.take() else {
            return false;
        };
        let staged = StagedRange { page_offset, range };
        if !self.staged_ranges.contains(&staged) {
            self.staged_ranges.push(staged);
        }
        self.range_anchor = None;
        self.line_selection = LineSelection::Picking;
        true
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn has_active_range(&self, expected_key: &ReviewNoteKey, page: &Page) -> bool {
        self.note_key.as_ref() == Some(expected_key) && self.active_range_on(page).is_some()
    }

    pub(crate) fn active_range_on(&self, page: &Page) -> Option<VisibleRange> {
        let range = self.active_range.as_ref()?;
        page_rows_match_text(page, range).then(|| range.clone())
    }

    /// Revalidate every staged range AND the active range against `expected_key` and
    /// live `patches`. Returns `None` if the bound key/patch_stamp changed or any
    /// staged range no longer matches `patches`.
    pub(crate) fn validated_ranges(
        &self,
        expected_key: &ReviewNoteKey,
        patches: &[&FileChange],
        page: &Page,
    ) -> Option<Vec<(usize, VisibleRange)>> {
        if self.note_key.as_ref() != Some(expected_key)
            || compute_patch_stamp(patches) != expected_key.patch_stamp
        {
            return None;
        }
        let current_offset = self.open.as_ref().map_or(0, |o| o.offset);
        let mut out = Vec::with_capacity(self.staged_ranges.len() + 1);
        for staged in &self.staged_ranges {
            if !range_matches_patches(staged, patches) {
                return None;
            }
            out.push((staged.page_offset, staged.range.clone()));
        }
        if let Some(active) = self.active_range_on(page) {
            if !out
                .iter()
                .any(|(off, r)| *off == current_offset && *r == active)
            {
                out.push((current_offset, active));
            }
        } else if self.active_range.is_some() {
            // An active range existed on this state, so failing `active_range_on(page)`
            // means the visible page changed underneath the selection.
            return None;
        } else if out.is_empty()
            && let Some(line) = self.selected_line(page)
        {
            let src = page.lines.get(line.rows.start).and_then(|l| l.source);
            out.push((
                current_offset,
                VisibleRange {
                    rows: line.rows.clone(),
                    hunk: 0,
                    start_line: src,
                    end_line: src,
                    text: line.text.clone(),
                    label: format!("row {}", line.rows.start + 1),
                    partial: line.partial,
                },
            ));
        }
        Some(out)
    }

    pub(crate) fn context(
        &self,
        path: &str,
        offset: usize,
        page: &Page,
    ) -> Option<ox_desk_core::mentions::ComposerContext> {
        let (rows, excerpt) = if let Some(line) = self.selected_line(page) {
            (line.rows.clone(), line.text.clone())
        } else {
            (0..page.lines.len(), page.plain()?)
        };
        // A mixed hunk refers to the new file. Deletion-only selections
        // refer to the old file, whose coordinates can be much larger.
        let lines = &page.lines[rows.clone()];
        let deleted = lines
            .iter()
            .all(|line| line.kind == file_change::Kind::Removed || line.source.is_none());
        let mut numbers = lines
            .iter()
            .filter(|line| deleted || line.kind != file_change::Kind::Removed)
            .filter_map(|line| line.source);
        let first = numbers.next();
        let last = numbers.next_back().or(first);
        Some(ox_desk_core::mentions::ComposerContext::DiffRange {
            path: path.into(),
            start_line: first.unwrap_or(offset + rows.start + 1),
            end_line: last.unwrap_or(offset + rows.end),
            excerpt,
            note: first.is_none().then(|| "Visible patch rows".into()),
        })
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
        self.cancel_line_selection();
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

pub(crate) const REVIEW_CONTEXT_FULL_NOTICE: &str =
    "Composer context is full (16 items). Remove a context item before adding another review note.";

/// Stage Mobile review diff ranges into `contexts` (bounded by `MAX_QUEUE_DEPTH`).
/// Returns `Err(REVIEW_CONTEXT_FULL_NOTICE)` without mutating `contexts` when zero slots remain,
/// so the caller leaves the active review note and selection intact.
pub(crate) fn try_stage_review_contexts(
    contexts: &mut Vec<ox_desk_core::mentions::ComposerContext>,
    path: &str,
    scope_tag: Option<&str>,
    ranges: &[(usize, VisibleRange)],
    note: &str,
) -> Result<usize, &'static str> {
    let available = ox_desk_core::mentions::MAX_QUEUE_DEPTH.saturating_sub(contexts.len());
    let staged = review_contexts(path, scope_tag, ranges, note, available);
    if staged.is_empty() {
        return Err(REVIEW_CONTEXT_FULL_NOTICE);
    }
    let added = staged.len();
    contexts.extend(staged);
    Ok(added)
}

/// Build `ComposerContext::DiffRange` composer context chips from one or more
/// validated Mobile diff ranges, optional scope tag, and optional review note.
pub(crate) fn review_contexts(
    path: &str,
    scope_tag: Option<&str>,
    ranges: &[(usize, VisibleRange)],
    note: &str,
    available_slots: usize,
) -> Vec<ox_desk_core::mentions::ComposerContext> {
    if ranges.is_empty() || available_slots == 0 {
        return Vec::new();
    }
    let trimmed_note = note.trim();
    let scope_prefix = scope_tag.map(str::trim).filter(|s| !s.is_empty());
    let total = ranges.len();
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
    let coords = |(offset, r): &(usize, VisibleRange)| -> (usize, usize) {
        let start = r.start_line.unwrap_or(offset + r.rows.start + 1);
        let end = r.end_line.unwrap_or(offset + r.rows.end);
        (start, end)
    };

    let individual_count = if total <= available_slots {
        total
    } else {
        available_slots.saturating_sub(1)
    };
    let mut out = Vec::with_capacity(total.min(available_slots));
    for (idx, item) in ranges.iter().take(individual_count).enumerate() {
        let (start_line, end_line) = coords(item);
        let range_desc = if total > 1 {
            format!("Range {}/{total} ({})", idx + 1, item.1.label)
        } else {
            item.1.label.clone()
        };
        out.push(ox_desk_core::mentions::ComposerContext::DiffRange {
            path: path.into(),
            start_line,
            end_line,
            excerpt: item.1.text.clone(),
            note: Some(format_meta(range_desc)),
        });
    }
    if individual_count < total {
        let tail = &ranges[individual_count..];
        let start_line = tail.iter().map(|it| coords(it).0).min().unwrap_or(1);
        let end_line = tail
            .iter()
            .map(|it| coords(it).1)
            .max()
            .unwrap_or(start_line);
        let mut combined_excerpt = String::new();
        let mut labels = Vec::with_capacity(tail.len());
        for (offset, (_, r)) in tail.iter().enumerate() {
            if offset > 0 {
                if !combined_excerpt.ends_with('\n') {
                    combined_excerpt.push('\n');
                }
                combined_excerpt.push_str("...\n");
            }
            combined_excerpt.push_str(&r.text);
            labels.push(format!(
                "Range {}/{total} ({})",
                individual_count + offset + 1,
                r.label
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
        let fc = FileChange::new("src/a.rs", "+line\n");
        let key = state
            .note_key_for("host-1", "src/a.rs", &[&fc], None, None)
            .unwrap();
        state.toggle("src/a.rs");
        state.toggle_line_selection(key);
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
    fn selected_patch_rows_follow_hunks_across_pages() {
        let mut state = State::new(binding());
        let diff = "@@ -40,2 +90,2 @@\n context\n-old\n+new\n@@ -180 +210 @@\n+more";
        let fc = FileChange::new("src/a.rs", diff);
        let key = state
            .note_key_for("host-1", "src/a.rs", &[&fc], None, None)
            .unwrap();
        state.toggle("src/a.rs");
        state.toggle_line_selection(key);
        let page = file_change::page([diff], 2, PAGE_LINES);
        for (row, number) in [(0, 41), (1, 91), (3, 210)] {
            state.select_line(page.visible_line(row).unwrap());
            let Some(ox_desk_core::mentions::ComposerContext::DiffRange {
                start_line,
                end_line,
                ..
            }) = state.context("src/a.rs", 2, &page)
            else {
                panic!()
            };
            assert_eq!((start_line, end_line), (number, number));
        }
    }
    #[test]
    fn selection_requires_its_mode_current_page_bytes_and_open_file() {
        let mut state = State::new(binding());
        let fc = FileChange::new("src/a.rs", "+before\n-next\n");
        let key = state
            .note_key_for("host-1", "src/a.rs", &[&fc], None, None)
            .unwrap();
        let original = file_change::page(["+before\n-next\n"], 0, PAGE_LINES);
        let changed = file_change::page(["+after\n-next\n"], 0, PAGE_LINES);
        let line = original.visible_line(0).unwrap();
        state.toggle("src/a.rs");
        state.select_line(line.clone());
        assert!(state.selected_line(&original).is_none());

        state.toggle_line_selection(key);
        state.select_line(line.clone());
        assert_eq!(state.selected_line(&original), Some(&line));
        assert_eq!(
            state.context("src/a.rs", 0, &original).unwrap().excerpt(),
            "+before"
        );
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
        let fc = FileChange::new("src/a.rs", diff);
        let patches = [&fc];
        let key = state
            .note_key_for("host-1", "src/a.rs", &patches, Some("origin/main"), None)
            .unwrap();
        let page = file_change::page([diff], 0, PAGE_LINES);
        state.toggle("src/a.rs");
        state.bind_note_key(key.clone());
        assert!(state.select_hunk_on_page(&page, 2));
        assert!(state.stage_active_range());
        state.select_row_on_page(&page, 6);
        state.select_row_on_page(&page, 7);
        let combined = state.validated_ranges(&key, &patches, &page).unwrap();
        assert_eq!(combined.len(), 2);
        let chips = review_contexts(
            "src/a.rs",
            Some("Branch origin/main...HEAD"),
            &combined,
            "Verify error path on mobile.",
            ox_desk_core::mentions::MAX_QUEUE_DEPTH,
        );
        assert_eq!(chips.len(), 2);
        let formatted = ox_desk_core::mentions::attributed("Existing draft", &chips);
        assert!(formatted.contains("Existing draft\n\n### Diff · src/a.rs:10-10"));
        assert!(formatted.contains("### Diff · src/a.rs:30-31"));
        assert!(
            formatted
                .contains("[Branch origin/main...HEAD] Range 1/2 (before line 10, after line 10)")
        );
        assert!(formatted.contains("[Branch origin/main...HEAD] Range 2/2 (after lines 30-31)"));
        assert!(formatted.contains("Verify error path on mobile."));

        // Zero remaining composer context slots MUST fail closed with a notice without
        // mutating existing contexts, allowing the active note and ranges to remain intact
        // until a composer slot is freed.
        let mut full_contexts: Vec<_> = (0..ox_desk_core::mentions::MAX_QUEUE_DEPTH)
            .map(
                |idx| ox_desk_core::mentions::ComposerContext::MessageQuote {
                    role: "Agent".into(),
                    excerpt: format!("existing-{idx}"),
                },
            )
            .collect();
        let typed_note = "Preserve my mobile inline review note.";
        assert_eq!(
            try_stage_review_contexts(
                &mut full_contexts,
                "src/a.rs",
                Some("Branch origin/main...HEAD"),
                &combined,
                typed_note,
            ),
            Err(REVIEW_CONTEXT_FULL_NOTICE)
        );
        assert_eq!(full_contexts.len(), ox_desk_core::mentions::MAX_QUEUE_DEPTH);
        assert!(state.picking_line());
        assert_eq!(
            state.validated_ranges(&key, &patches, &page).unwrap().len(),
            2
        );

        full_contexts.pop();
        assert_eq!(
            try_stage_review_contexts(
                &mut full_contexts,
                "src/a.rs",
                Some("Branch origin/main...HEAD"),
                &combined,
                typed_note,
            ),
            Ok(1)
        );
        assert_eq!(full_contexts.len(), ox_desk_core::mentions::MAX_QUEUE_DEPTH);
        let staged_tail = ox_desk_core::mentions::attributed("", &full_contexts[15..]);
        assert!(staged_tail.contains(typed_note));
    }

    #[test]
    fn checkpoint_notes_and_restore_permission_follow_the_selected_turn() {
        let mut state = State::new(binding());
        state.select_checkpoint(Some("a".into()));
        state.restore_target = Some((state.binding.thread.clone(), "a".into()));
        state.select_checkpoint(Some("b".into()));
        assert!(state.restore_target.is_none());
        state.set_scope(ReviewScope::Uncommitted);
        state.inspecting = true;
        assert_eq!(
            state.scope_identity(None, None),
            Some(ScopeIdentity::Checkpoint("b".into()))
        );
        state.set_scope(ReviewScope::Uncommitted);
        assert_eq!(
            state.scope_identity(None, None),
            Some(ScopeIdentity::Uncommitted)
        );
    }
    #[test]
    fn review_notes_bind_to_exact_identity_revalidate_across_pages_and_reject_refreshed_patches() {
        use std::fmt::Write as _;
        let mut state = State::new(binding());
        state.set_scope(ReviewScope::Uncommitted);

        // Build a two-page diff so hunk 1 is on page 0 and hunk 2 is on page 1 (`offset = PAGE_LINES`).
        let mut long_diff =
            String::from("--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n-old_top\n+new_top\n");
        for i in 0..PAGE_LINES {
            let _ = writeln!(long_diff, " context_{i}");
        }
        long_diff.push_str("@@ -100,1 +100,2 @@\n+tail_one\n+tail_two\n");

        let fc_v1 = FileChange::new("src/a.rs", long_diff.as_str());
        let patches_v1 = [&fc_v1];
        let key_a_v1 = state
            .note_key_for(
                "pair-1|https://host.example",
                "src/a.rs",
                &patches_v1,
                None,
                None,
            )
            .unwrap();
        let page0 = file_change::page([long_diff.as_str()], 0, PAGE_LINES);
        let page1 = file_change::page([long_diff.as_str()], PAGE_LINES, PAGE_LINES);

        state.toggle("src/a.rs");
        state.bind_note_key(key_a_v1.clone());
        assert!(state.select_hunk_on_page(&page0, 2));
        assert!(state.stage_active_range());

        // Move to page 2 of the SAME file and select a second range.
        state.set_offset("src/a.rs", PAGE_LINES);
        let hunk2_row = page1
            .lines
            .iter()
            .position(|l| l.kind == file_change::Kind::Hunk)
            .unwrap();
        assert!(state.select_hunk_on_page(&page1, hunk2_row));
        let valid_across_pages = state
            .validated_ranges(&key_a_v1, &patches_v1, &page1)
            .expect("both page 0 staged hunk and page 1 active hunk must validate");
        assert_eq!(valid_across_pages.len(), 2);

        // Stash file A's note, switch to file B, verify clean isolation, then restore file A.
        let mut drafts = NoteDrafts::default();
        drafts.save(
            key_a_v1.clone(),
            SavedReviewNote {
                text: "Check top and tail hunks".into(),
                staged: state.staged_ranges().to_vec(),
            },
        );
        state.toggle("src/b.rs");
        assert!(!state.picking_line());
        assert!(state.active_note_key().is_none());

        let fc_b = FileChange::new("src/b.rs", "@@ -1 +1 @@\n-b1\n+b2\n");
        let key_b = state
            .note_key_for(
                "pair-1|https://host.example",
                "src/b.rs",
                &[&fc_b],
                None,
                None,
            )
            .unwrap();
        assert!(drafts.get(&key_b).is_none());

        // Different host or thread must also never match file A's saved note.
        let mut key_other_host = key_a_v1.clone();
        key_other_host.host = "pair-2|https://other.example".into();
        assert!(drafts.get(&key_other_host).is_none());

        // Reopen file A with unchanged patch_stamp: saved note restores cleanly.
        state.toggle("src/a.rs");
        let saved = drafts.get(&key_a_v1).unwrap().clone();
        state.restore_saved_note(key_a_v1.clone(), &saved);
        assert!(state.picking_line());
        assert_eq!(
            state
                .validated_ranges(&key_a_v1, &patches_v1, &page0)
                .unwrap()
                .len(),
            1
        );

        // Now simulate a host Git diff refresh that changes hunk 1 in `src/a.rs`.
        let updated_diff = long_diff.replacen("+new_top", "+mutated_after_refresh", 1);
        let fc_v2 = FileChange::new("src/a.rs", updated_diff.as_str());
        let patches_v2 = [&fc_v2];
        let key_a_v2 = state
            .note_key_for(
                "pair-1|https://host.example",
                "src/a.rs",
                &patches_v2,
                None,
                None,
            )
            .unwrap();
        assert_ne!(key_a_v1.patch_stamp, key_a_v2.patch_stamp);
        let page0_v2 = file_change::page([updated_diff.as_str()], 0, PAGE_LINES);

        // Old staged ranges MUST reject both against `patches_v2` (with old key) and `key_a_v2`.
        assert!(
            state
                .validated_ranges(&key_a_v1, &patches_v2, &page0_v2)
                .is_none()
        );
        assert!(
            state
                .validated_ranges(&key_a_v2, &patches_v2, &page0_v2)
                .is_none()
        );

        drafts.prune_superseded(&key_a_v2);
        assert!(
            drafts.get(&key_a_v1).is_none(),
            "refresh with new patch_stamp must evict stale saved draft for the old stamp"
        );
        drafts.save(
            key_a_v2.clone(),
            SavedReviewNote {
                text: "Fresh v2 note".into(),
                staged: Vec::new(),
            },
        );
        assert!(drafts.get(&key_a_v2).is_some());
        drafts.remove(&key_a_v2);
        assert!(drafts.get(&key_a_v2).is_none());
    }
}
