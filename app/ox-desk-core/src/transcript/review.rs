//! Turn-scoped changes and plans shared by conversation runtimes.
use super::item::{FileChange, Item};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Reviews {
    order: VecDeque<String>,
    turns: HashMap<String, TurnReview>,
    /// Identifies this content within the process: zero for the empty default, and
    /// a number no other value has had after any change. Two equal stamps mean equal
    /// reviews, so a reader can tell "unchanged" without comparing every diff.
    #[serde(skip, default = "fresh_stamp")]
    stamp: u64,
    /// Per-turn mutation stamps so projections can serialize and diff only turns
    /// touched since a subscriber's previous `stamp`.
    #[serde(skip)]
    turn_stamps: HashMap<String, u64>,
    /// Last stamp at which `order` changed (or `u64::MAX` when deserialized).
    #[serde(skip, default = "fresh_stamp")]
    order_stamp: u64,
}

fn fresh_stamp() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Reviews {
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Step {
    pub text: String,
    pub status: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TurnReview {
    aggregate: Option<Vec<FileChange>>,
    // Multiple edits to one path are kept in request order.
    items: Vec<(String, Vec<FileChange>)>,
    pub explanation: Option<String>,
    pub steps: Vec<Step>,
    pub plan_text: String,
    #[serde(skip)]
    summary: OnceLock<Option<ChangeSummary>>,
    /// Stamp of the last mutation to `aggregate` or `items`, so `diff_since`
    /// can skip serializing file diffs when only plan/step fields changed.
    #[serde(skip, default = "fresh_stamp")]
    files_stamp: u64,
}

impl Default for TurnReview {
    fn default() -> Self {
        Self {
            aggregate: None,
            items: Vec::new(),
            explanation: None,
            steps: Vec::new(),
            plan_text: String::new(),
            summary: OnceLock::new(),
            files_stamp: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeSummary {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub partial: bool,
}

impl ChangeSummary {
    pub fn files_label(self) -> String {
        match self.files {
            1 => "1 file".into(),
            n => format!("{n} files"),
        }
    }

    pub fn accessibility_label(self) -> String {
        let files = self.files_label();
        if self.partial && self.added == 0 && self.removed == 0 {
            return format!("Review this turn. {files} changed. Line counts unavailable.");
        }
        format!(
            "Review this turn. {files} changed. {} added, {} removed.{}",
            self.added,
            self.removed,
            if self.partial {
                " Partial line counts."
            } else {
                ""
            },
        )
    }
}

impl Reviews {
    pub(crate) fn clone_for_fork(&self) -> Self {
        let stamp = fresh_stamp();
        let turn_stamps = self.turns.keys().map(|k| (k.clone(), stamp)).collect();
        let mut turns = self.turns.clone();
        for review in turns.values_mut() {
            review.files_stamp = stamp;
        }
        Self {
            order: self.order.clone(),
            turns,
            stamp,
            turn_stamps,
            order_stamp: stamp,
        }
    }

    pub(crate) fn stamp(&self) -> u64 {
        self.stamp
    }

    pub(crate) fn turn(&mut self, id: &str, history: bool) -> &mut TurnReview {
        // The caller can change the turn through the reference.
        let stamp = fresh_stamp();
        self.stamp = stamp;
        let mut inserted = false;
        let review = self.turns.entry(id.to_owned()).or_insert_with(|| {
            inserted = true;
            if history {
                self.order.push_back(id.to_owned());
            } else {
                self.order.push_front(id.to_owned());
            }
            TurnReview::default()
        });
        if inserted {
            self.order_stamp = stamp;
        }
        self.turn_stamps.insert(id.to_owned(), stamp);
        review
    }

    pub(crate) fn initial_history_order<'a>(
        &mut self,
        page: impl Iterator<Item = &'a str> + Clone,
    ) {
        // Live notifications can mention an older turn while the first page is in flight.
        // History establishes their relative order. Newly streamed turns absent from it stay first.
        let included: HashSet<&str> = page.clone().collect();
        let stamp = fresh_stamp();
        self.stamp = stamp;
        self.order_stamp = stamp;
        self.order.retain(|id| !included.contains(id.as_str()));
        self.order.extend(page.map(str::to_owned));
    }

    /// Advance a cached turn's `plan_text` in place when an `AppendTarget::Plan`
    /// delta already carries the exact suffix on the wire, avoiding O(N^2)
    /// `TimelineState` patches during plan streaming. Returns true when synced.
    pub(crate) fn sync_appended_plan_text(
        &self,
        turn: &str,
        appended: &str,
        cached: &mut serde_json::Value,
    ) -> bool {
        let Some(review) = self.turns.get(turn) else {
            return false;
        };
        let Some(prev) = cached
            .get_mut("turns")
            .and_then(|t| t.get_mut(turn))
            .and_then(|t| t.get_mut("plan_text"))
            .and_then(|v| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            })
        else {
            return false;
        };
        let prev_len = prev.len();
        if review.plan_text.len() != prev_len + appended.len()
            || !review.plan_text.ends_with(appended)
        {
            return false;
        }
        let check_start = prev_len.saturating_sub(64);
        if prev.as_bytes()[check_start..] != review.plan_text.as_bytes()[check_start..prev_len] {
            return false;
        }
        prev.push_str(appended);
        true
    }

    /// Update a previously-serialized `reviews` JSON object in place for only the
    /// turns modified since `since_stamp`, returning the RFC 7386 merge patch if
    /// anything changed.
    #[cfg(test)]
    pub(crate) fn diff_since(
        &self,
        since_stamp: u64,
        cached: &mut serde_json::Value,
    ) -> Option<serde_json::Value> {
        self.diff_since_with_synced_plans(since_stamp, cached, &HashSet::new())
    }

    pub(crate) fn diff_since_with_synced_plans(
        &self,
        since_stamp: u64,
        cached: &mut serde_json::Value,
        synced_plan_turns: &HashSet<&str>,
    ) -> Option<serde_json::Value> {
        let Some(cached_obj) = cached.as_object_mut() else {
            let fresh = serde_json::json!(self);
            let patch = crate::host_protocol::patch::diff(cached, &fresh);
            *cached = fresh;
            return patch;
        };
        let mut patch = serde_json::Map::new();
        if self.order_stamp > since_stamp || !cached_obj.contains_key("order") {
            let next_order = serde_json::json!(&self.order);
            let changed = cached_obj.get("order") != Some(&next_order);
            if changed {
                cached_obj.insert("order".into(), next_order.clone());
                patch.insert("order".into(), next_order);
            }
        }
        let cached_turns = cached_obj
            .entry("turns".to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !cached_turns.is_object() {
            *cached_turns = serde_json::Value::Object(serde_json::Map::new());
        }
        let cached_turns = cached_turns.as_object_mut().expect("object inserted above");
        let mut turns_patch = serde_json::Map::new();
        // Remove turns that no longer exist.
        let removed: Vec<String> = cached_turns
            .keys()
            .filter(|id| !self.turns.contains_key(id.as_str()))
            .cloned()
            .collect();
        for id in removed {
            cached_turns.remove(&id);
            turns_patch.insert(id, serde_json::Value::Null);
        }
        // Only serialize and diff turns whose stamp advanced past `since_stamp`
        // (or that were deserialized without a per-turn stamp or missing from cache).
        for (id, review) in &self.turns {
            let turn_stamp = self.turn_stamps.get(id).copied().unwrap_or(self.stamp);
            if turn_stamp <= since_stamp && cached_turns.contains_key(id) {
                continue;
            }
            if let Some(serde_json::Value::Object(prev_obj)) = cached_turns.get_mut(id)
                && review.files_stamp <= since_stamp
                && prev_obj.contains_key("aggregate")
                && prev_obj.contains_key("items")
            {
                // Fast path: file diffs did not change since `since_stamp`, so
                // compare/patch only scalar & plan fields without serializing
                // `aggregate` or `items`.
                let mut turn_diff = serde_json::Map::new();
                if !synced_plan_turns.contains(id.as_str())
                    && prev_obj.get("plan_text").and_then(|v| v.as_str())
                        != Some(review.plan_text.as_str())
                {
                    let next = serde_json::Value::String(review.plan_text.clone());
                    prev_obj.insert("plan_text".into(), next.clone());
                    turn_diff.insert("plan_text".into(), next);
                }
                let prev_exp = prev_obj.get("explanation").and_then(|v| v.as_str());
                if prev_exp != review.explanation.as_deref() {
                    let next = match &review.explanation {
                        Some(s) => serde_json::Value::String(s.clone()),
                        None => serde_json::Value::Null,
                    };
                    prev_obj.insert("explanation".into(), next.clone());
                    turn_diff.insert("explanation".into(), next);
                }
                let steps_empty_same = review.steps.is_empty()
                    && prev_obj
                        .get("steps")
                        .and_then(|v| v.as_array())
                        .is_some_and(Vec::is_empty);
                if !steps_empty_same {
                    let next_steps = serde_json::json!(&review.steps);
                    if prev_obj.get("steps") != Some(&next_steps) {
                        prev_obj.insert("steps".into(), next_steps.clone());
                        turn_diff.insert("steps".into(), next_steps);
                    }
                }
                if !turn_diff.is_empty() {
                    turns_patch.insert(id.clone(), serde_json::Value::Object(turn_diff));
                }
                continue;
            }
            let next_val = serde_json::json!(review);
            match cached_turns.get(id) {
                Some(prev_val) => {
                    if let Some(turn_diff) = crate::host_protocol::patch::diff(prev_val, &next_val)
                    {
                        cached_turns.insert(id.clone(), next_val);
                        turns_patch.insert(id.clone(), turn_diff);
                    }
                }
                None => {
                    cached_turns.insert(id.clone(), next_val.clone());
                    turns_patch.insert(id.clone(), next_val);
                }
            }
        }
        if !turns_patch.is_empty() {
            patch.insert("turns".into(), serde_json::Value::Object(turns_patch));
        }
        (!patch.is_empty()).then_some(serde_json::Value::Object(patch))
    }

    /// Apply an RFC 7386 merge patch directly to `self` without re-serializing
    /// untouched turns. Returns the set of turn IDs whose file changes were modified.
    pub(crate) fn apply_merge_patch(&mut self, patch: serde_json::Value) -> HashSet<String> {
        let mut changed_files = HashSet::new();
        let serde_json::Value::Object(mut obj) = patch else {
            return changed_files;
        };
        let stamp = fresh_stamp();
        self.stamp = stamp;
        if let Some(order_val) = obj.remove("order") {
            self.order = serde_json::from_value(order_val).unwrap_or_default();
            self.order_stamp = stamp;
        }
        if let Some(turns_val) = obj.remove("turns") {
            match turns_val {
                serde_json::Value::Null => {
                    for (id, review) in self.turns.drain() {
                        if review.file_patches().next().is_some() {
                            changed_files.insert(id);
                        }
                    }
                    self.turn_stamps.clear();
                }
                serde_json::Value::Object(turn_patches) => {
                    for (id, turn_patch) in turn_patches {
                        if turn_patch.is_null() {
                            if let Some(removed) = self.turns.remove(&id)
                                && removed.file_patches().next().is_some()
                            {
                                changed_files.insert(id.clone());
                            }
                            self.turn_stamps.remove(&id);
                            continue;
                        }
                        self.turn_stamps.insert(id.clone(), stamp);
                        let Some(existing) = self.turns.get_mut(&id) else {
                            let added: TurnReview =
                                serde_json::from_value(turn_patch).unwrap_or_default();
                            if added.file_patches().next().is_some() {
                                changed_files.insert(id.clone());
                            }
                            self.turns.insert(id, added);
                            continue;
                        };
                        // Mutate patched fields directly in place without
                        // round-tripping untouched fields through serde_json.
                        let serde_json::Value::Object(mut fields) = turn_patch else {
                            let replaced: TurnReview =
                                serde_json::from_value(turn_patch).unwrap_or_default();
                            if !existing.file_patches().eq(replaced.file_patches()) {
                                changed_files.insert(id);
                            }
                            *existing = replaced;
                            continue;
                        };
                        if let Some(plan) = fields.remove("plan_text") {
                            existing.plan_text = serde_json::from_value(plan).unwrap_or_default();
                        }
                        if let Some(explanation) = fields.remove("explanation") {
                            existing.explanation =
                                serde_json::from_value(explanation).unwrap_or_default();
                        }
                        if let Some(steps) = fields.remove("steps") {
                            existing.steps = serde_json::from_value(steps).unwrap_or_default();
                        }
                        let patch_agg = fields.remove("aggregate");
                        let patch_items = fields.remove("items");
                        if patch_agg.is_some() || patch_items.is_some() {
                            let before: Vec<FileChange> =
                                existing.file_patches().cloned().collect();
                            if let Some(agg) = patch_agg {
                                existing.aggregate =
                                    serde_json::from_value(agg).unwrap_or_default();
                            }
                            if let Some(items) = patch_items {
                                existing.items = serde_json::from_value(items).unwrap_or_default();
                            }
                            existing.summary.take();
                            existing.files_stamp = stamp;
                            if !existing.file_patches().eq(before.iter()) {
                                changed_files.insert(id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.order.retain(|id| self.turns.contains_key(id));
        changed_files
    }

    pub fn turns(&self) -> impl Iterator<Item = (&str, &TurnReview)> {
        self.order.iter().map(|id| (id.as_str(), &self.turns[id]))
    }

    /// Newest first. The ordinal is the turn's position in the loaded conversation,
    /// including turns between reviews.
    pub fn content_turns(&self) -> impl Iterator<Item = (usize, &str, &TurnReview)> {
        self.turns()
            .enumerate()
            .filter(|(_, (_, review))| review.has_content())
            .map(|(index, (id, review))| (self.order.len() - index, id, review))
    }

    pub(super) fn changed_file_turns<'a>(&'a self, next: &'a Self) -> HashSet<&'a str> {
        self.turns
            .keys()
            .chain(
                next.turns
                    .keys()
                    .filter(|turn| !self.turns.contains_key(*turn)),
            )
            .filter(|turn| {
                let patches = |reviews: &'a Self| {
                    reviews
                        .turns
                        .get(*turn)
                        .into_iter()
                        .flat_map(TurnReview::file_patches)
                };
                !patches(self).eq(patches(next))
            })
            .map(String::as_str)
            .collect()
    }

    pub fn get(&self, turn: &str) -> Option<&TurnReview> {
        self.turns.get(turn)
    }

    /// Record a projected item (such as `Item::FileChange` or `Item::Plan`) into
    /// `turn`'s review state, ordering newer turns first.
    pub fn record_item(&mut self, turn: &str, item_id: &str, item: &Item) {
        self.turn(turn, false).observe_item(item_id, item, false);
    }
}

impl TurnReview {
    pub fn has_plan(&self) -> bool {
        self.explanation
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self.steps.iter().any(|step| !step.text.trim().is_empty())
            || !self.plan_text.trim().is_empty()
    }

    pub fn has_content(&self) -> bool {
        self.has_plan()
            || self
                .file_patches()
                .any(|patch| !patch.path.trim().is_empty() || !patch.diff.trim().is_empty())
    }

    pub(crate) fn diff(&mut self, diff: String) {
        self.summary.take();
        self.aggregate = Some(split_patch(&diff));
        self.files_stamp = fresh_stamp();
    }

    pub(crate) fn files(&mut self, item: &str, changes: &[FileChange], historical: bool) {
        if let Some((_, previous)) = self.items.iter_mut().find(|(id, _)| id == item) {
            if !historical && previous.as_slice() != changes {
                self.summary.take();
                changes.clone_into(previous);
                self.files_stamp = fresh_stamp();
            }
        } else {
            self.summary.take();
            self.items.push((item.into(), changes.to_owned()));
            self.files_stamp = fresh_stamp();
        }
    }

    pub(crate) fn observe_item(&mut self, id: &str, item: &Item, historical: bool) {
        match item {
            Item::FileChange { changes, status }
                if matches!(status.as_str(), "completed" | "inProgress") =>
            {
                self.files(id, changes, historical)
            }
            Item::FileChange { .. } if !historical => self.files(id, &[], false),
            Item::Plan { text } if !historical || self.plan_text.is_empty() => {
                self.plan_text.clone_from(text)
            }
            _ => {}
        }
    }

    pub fn patch(&self) -> String {
        if let Some(files) = &self.aggregate {
            return files.iter().map(|file| file.diff.as_ref()).collect();
        }
        let mut result = String::new();
        for file in self
            .items
            .iter()
            .flat_map(|(_, files)| files)
            .filter(|f| !f.diff.is_empty())
        {
            if !result.is_empty() && !result.ends_with('\n') {
                result.push('\n');
            }
            result.push_str(&file.diff);
        }
        result
    }

    pub fn file_patch(&self, path: &str) -> String {
        let mut text = String::new();
        for patch in self.file_patches().filter(|patch| patch.path == path) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&patch.diff);
        }
        text
    }

    fn file_patches(&self) -> impl Iterator<Item = &FileChange> {
        let items = self.items.iter().flat_map(|(_, files)| files);
        self.aggregate
            .as_deref()
            .into_iter()
            .flatten()
            .chain(items.take_while(|_| self.aggregate.is_none()))
    }

    /// Counts only the patches recorded for this turn. An aggregate patch takes
    /// precedence over tool patches, as it does in the review view.
    pub fn change_summary(&self) -> Option<ChangeSummary> {
        *self.summary.get_or_init(|| {
            let mut paths = HashSet::new();
            let (mut added, mut removed, mut partial) = (0, 0, false);
            for patch in self.file_patches() {
                if patch.path.trim().is_empty() {
                    partial = true;
                    continue;
                }
                paths.insert(patch.path.as_str());
                let (a, r, complete) = patch_counts(&patch.diff);
                added += a;
                removed += r;
                partial |= !complete;
            }
            (!paths.is_empty()).then_some(ChangeSummary {
                files: paths.len(),
                added,
                removed,
                partial,
            })
        })
    }

    /// File groups borrow their patches so an unopened/closed file need not copy its text.
    pub fn file_groups(&self) -> Vec<(&str, Vec<&FileChange>)> {
        let mut groups = Vec::<(&str, Vec<&FileChange>)>::new();
        let mut index = HashMap::<&str, usize>::new();
        for patch in self.file_patches() {
            let position = *index.entry(&patch.path).or_insert_with(|| {
                groups.push((&patch.path, Vec::new()));
                groups.len() - 1
            });
            groups[position].1.push(patch);
        }
        groups
    }
}

fn header_path(line: &str, prefix: &str) -> Option<String> {
    let raw = line
        .strip_prefix(prefix)?
        .trim_end_matches(['\r', '\n'])
        .split('\t')
        .next()?;
    let path = raw.trim_matches('"');
    if path.is_empty() || path == "/dev/null" {
        return None;
    }
    Some(
        path.strip_prefix("a/")
            .or_else(|| path.strip_prefix("b/"))
            .unwrap_or(path)
            .to_owned(),
    )
}

fn section_name(section: &str) -> String {
    let headers = || section.lines().take_while(|line| !line.starts_with("@@"));
    headers()
        .find_map(|line| header_path(line, "+++ "))
        .or_else(|| headers().find_map(|line| header_path(line, "--- ")))
        .or_else(|| headers().find_map(|line| line.strip_prefix("rename to ").map(str::to_owned)))
        .or_else(|| {
            section
                .lines()
                .next()?
                .rsplit_once(" b/")
                .map(|(_, p)| p.trim_end_matches('"').to_owned())
        })
        .unwrap_or_else(|| "Patch".into())
}

fn hunk_size(line: &str) -> Option<(usize, usize)> {
    let mut fields = line.strip_prefix("@@ ")?.split_ascii_whitespace();
    fn count(field: &str) -> Option<usize> {
        let (start, length) = field.split_once(',').unwrap_or((field, "1"));
        start.parse::<usize>().ok()?;
        length.parse().ok()
    }
    let old = count(fields.next()?.strip_prefix('-')?)?;
    let new = count(fields.next()?.strip_prefix('+')?)?;
    (fields.next()? == "@@").then_some((old, new))
}

fn metadata_only_patch(diff: &str) -> bool {
    let binary = diff.lines().any(|line| {
        line.strip_prefix("Binary files ")
            .and_then(|paths| paths.strip_suffix(" differ"))
            .is_some_and(|paths| paths.contains(" and "))
    });
    if binary {
        return true;
    }
    let has = |prefix: &str| diff.lines().any(|line| line.starts_with(prefix));
    has("diff --git ")
        && ((has("rename from ") && has("rename to "))
            || (has("copy from ") && has("copy to "))
            || (has("old mode ") && has("new mode "))
            || diff.lines().any(|line| line == "GIT binary patch"))
}

fn patch_counts(diff: &str) -> (usize, usize, bool) {
    let (mut added, mut removed) = (0, 0);
    let (mut unified, mut complete) = (false, true);
    let mut remaining = (0usize, 0usize);
    for line in diff.lines() {
        if let Some(size) = hunk_size(line) {
            complete &= remaining == (0, 0);
            remaining = size;
            unified = true;
        } else if remaining != (0, 0) {
            match line.as_bytes().first() {
                Some(b' ') if remaining.0 > 0 && remaining.1 > 0 => {
                    remaining.0 -= 1;
                    remaining.1 -= 1;
                }
                Some(b'-') if remaining.0 > 0 => {
                    remaining.0 -= 1;
                    removed += 1;
                }
                Some(b'+') if remaining.1 > 0 => {
                    remaining.1 -= 1;
                    added += 1;
                }
                _ if line == r"\ No newline at end of file" => {}
                _ => complete = false,
            }
        } else if line.starts_with("@@")
            || (line.starts_with('+') && !line.starts_with("+++ "))
            || (line.starts_with('-') && !line.starts_with("--- "))
        {
            // Raw text and malformed hunks cannot provide reliable line counts.
            complete = false;
        }
    }
    (
        added,
        removed,
        complete && remaining == (0, 0) && (unified || metadata_only_patch(diff)),
    )
}

pub fn split_patch(diff: &str) -> Vec<FileChange> {
    if diff.trim().is_empty() {
        return vec![];
    }
    let mut boundaries = Vec::new();
    let mut offset = 0;
    let mut hunk = (0usize, 0usize);
    let mut lines = diff.split_inclusive('\n').peekable();
    let git = diff.lines().any(|line| line.starts_with("diff --git "));
    while let Some(line) = lines.next() {
        if (git && line.starts_with("diff --git "))
            || (!git
                && hunk == (0, 0)
                && line.starts_with("--- ")
                && lines.peek().is_some_and(|s| s.starts_with("+++ ")))
        {
            boundaries.push(offset);
        }
        if !git {
            if let Some(lengths) = hunk_size(line) {
                hunk = lengths;
            } else {
                match line.as_bytes().first() {
                    Some(b' ') => {
                        hunk.0 = hunk.0.saturating_sub(1);
                        hunk.1 = hunk.1.saturating_sub(1);
                    }
                    Some(b'-') => hunk.0 = hunk.0.saturating_sub(1),
                    Some(b'+') => hunk.1 = hunk.1.saturating_sub(1),
                    _ => {}
                }
            }
        }
        offset += line.len();
    }
    // Preserve leading format/preamble text when copying the first section.
    if let Some(first) = boundaries.first_mut() {
        *first = 0;
    } else {
        boundaries.push(0);
    }
    boundaries.push(diff.len());
    boundaries
        .windows(2)
        .map(|p| {
            let text = &diff[p[0]..p[1]];
            FileChange::new(section_name(text), text)
        })
        .collect()
}

/// Build a single-file unified diff from optional previous text and new text.
pub fn diff_change(path: &str, old: Option<&str>, new: &str, line: u64) -> Option<FileChange> {
    // Keep provider-controlled filenames from impersonating patch headers.
    if path.is_empty() || path.contains(['\n', '\r', '\t', '\0']) {
        return None;
    }
    if old == Some(new) {
        return None;
    }
    let old_lines: Vec<&str> = old.unwrap_or_default().split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let shared = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(old, new)| old == new)
        .count();
    let tail = old_lines[shared..]
        .iter()
        .rev()
        .zip(new_lines[shared..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let before = shared.saturating_sub(3);
    let after = tail.saturating_sub(3);
    let old_end = old_lines.len() - after;
    let new_end = new_lines.len() - after;
    let old_count = old_end - before;
    let new_count = new_end - before;
    let line = line.max(1);
    let hunk_start = |count| {
        line.saturating_add(before as u64)
            .saturating_sub(u64::from(count == 0))
    };
    let name = path.trim_start_matches('/');
    let source = old.map_or_else(|| "/dev/null".into(), |_| format!("a/{name}"));
    let old_start = hunk_start(old_count);
    let new_start = hunk_start(new_count);
    let mut patch = format!(
        "--- {source}\n+++ b/{name}\n@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
    );
    let mut push = |prefix, lines: &[&str]| {
        for line in lines {
            patch.push(prefix);
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
    };
    push(' ', &old_lines[before..shared]);
    push('-', &old_lines[shared..old_lines.len() - tail]);
    push('+', &new_lines[shared..new_lines.len() - tail]);
    push(' ', &old_lines[old_lines.len() - tail..old_end]);
    Some(FileChange::new(path, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Transcript;
    use serde_json::json;

    #[test]
    fn review_navigation_preserves_conversation_ordinals_and_ignores_empty_turns() {
        let mut reviews = Reviews::default();
        reviews.turn("intro", false);
        let edited = reviews.turn("edit", false);
        edited.files("rename", &[FileChange::new("main.rs", "")], true);
        let blank = reviews.turn("blank", false);
        blank.diff(" \n".into());
        blank.explanation = Some("  ".into());
        blank.steps.push(Step {
            text: "\t".into(),
            status: "completed".into(),
        });
        reviews.turn("plan", false).plan_text = "Verify the build".into();
        reviews.turn("reply", false);
        assert_eq!(
            reviews
                .content_turns()
                .map(|(ordinal, id, _)| (ordinal, id))
                .collect::<Vec<_>>(),
            [(4, "plan"), (2, "edit")]
        );
    }

    #[test]
    fn historical_files_and_plans_are_recovered_without_overwriting_live_patches() {
        let mut t = Transcript::default();
        t.reviews
            .turn("new", false)
            .files("a", &[FileChange::new("first.rs", "current")], false);
        t.add_history(serde_json::from_value(json!({"data":[
             {"id":"new","status":"inProgress","items":[{"type":"fileChange","id":"a","status":"inProgress","changes":[{"path":"first.rs","diff":"older snapshot"}]}]},
             {"id":"old","status":"completed","items":[
              {"type":"fileChange","id":"a","status":"completed","changes":[{"path":"same.rs","diff":"one"}]},
              {"type":"fileChange","id":"b","status":"completed","changes":[{"path":"same.rs","diff":"two"}]},
              {"type":"plan","id":"p","text":"Archived plan"}
             ]}
        ]})).unwrap()).unwrap();
        let mut turns = t.reviews.turns();
        let (new, r) = turns.next().unwrap();
        assert_eq!(new, "new");
        assert_eq!(&*r.file_groups()[0].1[0].diff, "current");
        let (old, r) = turns.next().unwrap();
        assert_eq!(old, "old");
        assert_eq!(r.plan_text, "Archived plan");
        assert_eq!(
            r.file_groups()[0]
                .1
                .iter()
                .map(|p| p.diff.as_ref())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
    }

    #[test]
    fn addition_deletion_and_rename_keep_exact_file_patches() {
        let add = "diff --git a/with space b/with space\n--- /dev/null\n+++ b/with space\n@@ -0,0 +1 @@\n+hello\n";
        let delete = "diff --git a/gone b/gone\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        let rename =
            "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new";
        let patches = split_patch(&format!("{add}{delete}{rename}"));
        assert_eq!(
            patches.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
            ["with space", "gone", "new"]
        );
        assert_eq!(
            patches.iter().map(|p| p.diff.as_ref()).collect::<Vec<_>>(),
            [add, delete, rename]
        );
    }

    #[test]
    fn line_counts_require_a_unified_hunk_or_a_non_text_patch_record() {
        assert_eq!(patch_counts("# Notes\n- one\n- two\n"), (0, 0, false));
        assert_eq!(patch_counts("-old\n+new\n"), (0, 0, false));
        assert_eq!(patch_counts("@@ -1 +1\n-old\n+new\n"), (0, 0, false));
        assert_eq!(patch_counts("@@ -x +y @@\n-old\n+new\n"), (0, 0, false));
        assert_eq!(
            patch_counts("@@ -1 +1 @@ heading\n-old\n+new\n"),
            (1, 1, true)
        );
        assert_eq!(
            patch_counts("@@ -1 +1 @@\n-old\n+new\n+extra\n"),
            (1, 1, false)
        );
        for record in [
            "diff --git a/a b/b\nrename from a\nrename to b\n",
            "diff --git a/a b/a\nold mode 100644\nnew mode 100755\n",
            "diff --git a/a b/a\nGIT binary patch\nliteral 0\nHcmV?d00001\n",
            "Binary files a/a and b/a differ\n",
        ] {
            assert_eq!(patch_counts(record), (0, 0, true), "{record}");
        }
        assert_eq!(patch_counts("rename to b\n"), (0, 0, false));
    }

    #[test]
    fn change_summary_counts_exact_patches_and_marks_missing_or_truncated_text() {
        let mut turn = TurnReview::default();
        turn.files(
            "first",
            &[
                FileChange::new(
                    "a.rs",
                    "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n----removed\n++++added\n",
                ),
                FileChange::new("unavailable.rs", ""),
            ],
            false,
        );
        turn.files(
            "second",
            &[FileChange::new("a.rs", "@@ -1,0 +1,2 @@\n+another\n")],
            false,
        );
        assert_eq!(
            turn.change_summary(),
            Some(ChangeSummary {
                files: 2,
                added: 2,
                removed: 1,
                partial: true,
            })
        );

        turn.diff("diff --git a/c b/c\n--- a/c\n+++ b/c\n@@ -1 +1,0 @@\n-old\n".into());
        assert_eq!(
            turn.change_summary(),
            Some(ChangeSummary {
                files: 1,
                added: 0,
                removed: 1,
                partial: false,
            })
        );
    }

    #[test]
    fn file_patch_joins_all_patches_for_one_path_in_order() {
        let mut turn = TurnReview::default();
        turn.files(
            "first",
            &[
                FileChange::new("a.rs", "+one"),
                FileChange::new("b.rs", "+other\n"),
            ],
            false,
        );
        turn.files("second", &[FileChange::new("a.rs", "+two\n")], false);
        assert_eq!(turn.file_patch("a.rs"), "+one\n+two\n");
        assert_eq!(turn.file_patch("b.rs"), "+other\n");
        assert_eq!(turn.file_patch("missing.rs"), "");
    }
}

#[cfg(test)]
mod ordering_tests {
    use super::*;
    #[test]
    fn old_notifications_do_not_displace_the_current_turn() {
        let mut state = Reviews::default();
        state.turn("old", false).diff("older patch".into());
        state.turn("current", true);
        state.initial_history_order(["current", "old"].into_iter());
        state.turn("old", false).diff("late replacement".into());
        assert_eq!(state.turns().next().unwrap().0, "current");
        assert!(!state.turns().next().unwrap().1.has_content());
        state.turn("background", false);
        state.initial_history_order(["current", "old"].into_iter());
        assert_eq!(
            state.turns().map(|(k, _)| k).collect::<Vec<_>>(),
            ["background", "current", "old"]
        );
    }
    #[test]
    fn header_shaped_content_in_unified_hunks_remains_in_its_file() {
        let patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n--- old text\n+++ new text\n--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let sections = split_patch(patch);
        assert_eq!(
            sections.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        assert_eq!(
            sections.iter().map(|x| x.diff.as_ref()).collect::<String>(),
            patch
        );
    }

    #[test]
    fn incremental_review_diff_and_merge_patch_match_full_round_trip() {
        let mut host = Reviews::default();
        host.turn("t1", false)
            .diff("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n".into());
        host.turn("t2", false).plan_text = "Step 1".into();

        let mut cached = serde_json::json!(&host);
        let stamp_after_init = host.stamp();
        let mut client: Reviews = serde_json::from_value(cached.clone()).unwrap();

        // Stream plan text on t2 only: t1 must not appear in patch and changed_files is empty.
        host.turn("t2", false).plan_text.push_str("\nStep 2");
        let plan_patch = host
            .diff_since(stamp_after_init, &mut cached)
            .expect("plan patch");
        assert!(plan_patch.get("order").is_none());
        let turns_obj = plan_patch["turns"].as_object().unwrap();
        assert_eq!(turns_obj.len(), 1);
        assert!(turns_obj.contains_key("t2"));
        assert!(!turns_obj.contains_key("t1"));
        let changed_files = client.apply_merge_patch(plan_patch);
        assert!(changed_files.is_empty());
        assert_eq!(client.get("t2").unwrap().plan_text, "Step 1\nStep 2");
        assert!(
            client
                .get("t1")
                .unwrap()
                .file_patches()
                .eq(host.get("t1").unwrap().file_patches())
        );

        // Edit file on t2: changed_files reports t2 and files match.
        let stamp_after_plan = host.stamp();
        host.turn("t2", false)
            .diff("--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\n".into());
        let diff_patch = host
            .diff_since(stamp_after_plan, &mut cached)
            .expect("diff patch");
        let changed_files = client.apply_merge_patch(diff_patch);
        assert!(changed_files.contains("t2"));
        assert!(!changed_files.contains("t1"));
        assert!(
            client
                .get("t2")
                .unwrap()
                .file_patches()
                .eq(host.get("t2").unwrap().file_patches())
        );

        // No further changes produces no patch.
        assert_eq!(host.diff_since(host.stamp(), &mut cached), None);

        // Removing a turn or receiving a partial/null patch keeps `order` and `turns` consistent
        // so iterating `turns()` never panics.
        let removed_files = client.apply_merge_patch(serde_json::json!({
            "turns": { "t2": null }
        }));
        assert!(removed_files.contains("t2"));
        assert_eq!(client.turns().count(), 1);
        assert!(client.get("t2").is_none());

        let cleared_files = client.apply_merge_patch(serde_json::json!({
            "turns": null
        }));
        assert!(cleared_files.contains("t1"));
        assert_eq!(client.turns().count(), 0);
    }
}
