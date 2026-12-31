//! A transcript is owned by its thread even when a different thread is selected.
pub mod item;
pub mod older;
pub mod review;
use crate::codex::history::TurnPage;
use crate::host_protocol::{AppendTarget, SessionOutcome, SessionResult};
use crate::output_rate::{Estimate, Reading, Sample, Stream};
use item::Item;
use std::collections::{HashMap, HashSet, VecDeque};
use std::{io, time::Instant};

#[derive(Clone, Copy, Debug)]
pub enum DeltaTarget {
    Agent,
    Plan,
    Command,
    File,
    Summary(usize),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ItemKey {
    pub turn: String,
    pub item: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Row {
    Message(ItemKey),
    Tools(VecDeque<ItemKey>),
}
impl Row {
    pub(crate) fn turn(&self) -> Option<&str> {
        match self {
            Self::Message(key) => Some(&key.turn),
            Self::Tools(keys) => keys.front().map(|key| key.turn.as_str()),
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub item: Item,
    pub revision: u64,
    pub output: String,
    position: i64,
    /// The revision after the last change that was anything but a pure suffix
    /// append (reply text, command output, plan text, file output, or the last
    /// reasoning summary part). A copy made at or after it lacks only the end.
    appending_since: u64,
}

/// Lossless serialized form of a transcript's heavy in-memory payload (entries,
/// row order, and per-turn diff reviews) for disk-backed idle swapping.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SwappedTranscript {
    order: VecDeque<Row>,
    entries: Vec<(ItemKey, Entry)>,
    reviews: review::Reviews,
}

/// Whether `e` is a user message with exactly this text and these attachments.
fn says(e: &Entry, text: &str, attachments: &[Option<String>]) -> bool {
    let Item::UserMessage { content, .. } = &e.item else {
        return false;
    };
    let said: Vec<_> = content.iter().filter_map(|c| c.text.as_deref()).collect();
    said.join("\n").trim() == text
        && content
            .iter()
            .filter(|c| c.text.is_none())
            .map(|c| c.path.as_ref())
            .eq(attachments.iter().map(Option::as_ref))
}

#[derive(Default)]
pub struct Transcript {
    pub(crate) guardian_review: bool,
    pub reviews: review::Reviews,
    pub usage: Option<crate::usage::TokenUsage>,
    output_stream: Option<Box<Stream>>,
    output_reading: Option<Box<Reading>>,
    order: VecDeque<Row>,
    entries: HashMap<ItemKey, Entry>,
    // A summary-part notification can arrive before any visible text. Keep its
    // place in the summary without creating a transcript row or splitting tools.
    pending_summaries: HashMap<ItemKey, Vec<String>>,
    /// Codex returns userMessage separately from the submitted additionalContext.
    /// Match only within this thread, until the turn ends.
    pub(crate) pending_sources: VecDeque<(String, crate::session_message::Source)>,
    /// A repeated live completion must not reopen a question someone already answered.
    pub(crate) async_question_items: HashSet<ItemKey>,
    front: i64,
    remeasure: HashSet<i64>,
    cursors: HashSet<String>,
    pub(crate) cursor: Option<String>,
    // Oldest turn in the paged history, including turns with no displayable items.
    oldest_paged_turn: Option<String>,
    pub(crate) loading: bool,
    pub(crate) ready: bool,
    pub(crate) unread: bool,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) send_options: bool,
    pub(crate) tier: Option<String>,
    pub(crate) command_notice: Option<String>,
    pub(crate) access: Option<crate::codex::access::Access>,
    /// The level a Codex thread grants its children, read from the same reply as `access`.
    pub(crate) ceiling: Option<crate::modes::Level>,
    pub(crate) error: Option<String>,
    pub(crate) active_turn: Option<String>,
    // Number of history rows inserted at the front, used to preserve the viewport.
    prepended: usize,
    pub(crate) last_finished: Option<String>,
    pub(crate) last_result: Option<SessionResult>,
    /// The turn whose completion this process watched, as opposed to one restored from history.
    pub(crate) live_result: Option<String>,
    goal_complete: bool,
    goal_reached_turn: Option<String>,
    /// The turn the user asked to stop, so its completion reads as stopped, not done.
    pub(crate) stop_requested: Option<String>,
    /// The last finished turn was interrupted by the user.
    pub(crate) interrupted: bool,
    pub(crate) verified: bool,
    /// Another client holds this thread's write lock (Codex refuses a second resume).
    pub(crate) native_live: bool,
    pub(crate) native_next: Option<std::time::Instant>,
    /// `updatedAt` from the last metadata read, and from the read the shown history is of.
    pub(crate) read_updated: i64,
    pub(crate) loaded_updated: i64,
    pub(crate) before_resume: Vec<crate::codex::activity::Activity>,
    items: std::sync::Mutex<ItemLog>,
    /// On a replica: the host sent this thread's items (a timeline), so changes to
    /// them apply. Until then they are ignored: they would build a partial history.
    pub(crate) host_based: bool,
    /// On a replica: how many items the host holds before the first one here.
    pub(crate) host_hidden: usize,
    /// On a replica: the page before the first item was asked for and has not come.
    pub(crate) host_paging: bool,
    /// On a replica: the host can load older history from the runtime.
    pub(crate) host_older: bool,
    /// On a replica: the thread's detail, with every merge patch the host sent applied.
    pub(crate) host_detail: serde_json::Value,
}

/// Which items changed since a reader last compared its copy, so that a streamed
/// reply costs that reader one item and not a pass over the whole history.
#[derive(Default)]
struct ItemLog {
    /// Identifies the items and their order within the process: zero for the empty
    /// default, and a number no other state has had after any change.
    stamp: u64,
    /// The stamp the reader last saw. `changed` is everything since.
    read: u64,
    /// Items changed or added at the end since `read`, oldest change first.
    changed: Vec<ItemKey>,
    /// Something else happened since `read`: items were put in front, or more
    /// changed than is worth listing. The reader compares everything.
    reshaped: bool,
}
impl ItemLog {
    fn stamp() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
    fn touch(&mut self, key: &ItemKey) {
        self.stamp = Self::stamp();
        if self.reshaped || self.changed.last() == Some(key) {
            return;
        }
        if self.changed.len() == 64 {
            self.reshape();
        } else {
            self.changed.push(key.clone());
        }
    }
    fn reshape(&mut self) {
        self.stamp = Self::stamp();
        self.reshaped = true;
        self.changed.clear();
    }
}

impl Transcript {
    /// Move this transcript's heavy entries, row order, and diff reviews out of
    /// memory while keeping all lightweight session metadata intact.
    pub fn take_swappable(&mut self) -> Option<SwappedTranscript> {
        if self.entries.is_empty() && self.reviews.is_empty() {
            return None;
        }
        let order = std::mem::take(&mut self.order);
        let entries = self.entries.drain().collect();
        self.entries.shrink_to_fit();
        let reviews = std::mem::take(&mut self.reviews);
        Some(SwappedTranscript {
            order,
            entries,
            reviews,
        })
    }

    /// Restore a previously swapped transcript payload bit-for-bit.
    pub fn restore_swapped(&mut self, swapped: SwappedTranscript) {
        self.order = swapped.order;
        self.entries = swapped.entries.into_iter().collect();
        self.reviews = swapped.reviews;
    }

    /// Copy the completed conversation history for a forked session, leaving
    /// turn-execution state (`active_turn`, `error`, `loading`) clean and marking
    /// the item log reshaped so subscribers receive the inherited timeline.
    pub(crate) fn clone_history(&self) -> Self {
        let mut log = ItemLog::default();
        if !self.order.is_empty() {
            log.reshape();
        }
        Self {
            reviews: self.reviews.clone_for_fork(),
            usage: self.usage.clone(),
            order: self.order.clone(),
            entries: self.entries.clone(),
            front: self.front,
            cursor: self.cursor.clone(),
            ready: true,
            verified: true,
            items: std::sync::Mutex::new(log),
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
    pub fn row(&self, ix: usize) -> Option<&Row> {
        self.order.get(ix)
    }
    /// The key of the first item held.
    pub(crate) fn first_key(&self) -> Option<&ItemKey> {
        match self.order.front()? {
            Row::Message(key) => Some(key),
            Row::Tools(group) => group.front(),
        }
    }
    pub(crate) fn holds(&self, key: &ItemKey) -> bool {
        self.entries.contains_key(key)
    }
    /// On a replica, the older cursor: one per page the host still holds before the
    /// first item here, so a reader sees each page arrive, then the host's own.
    pub(crate) fn set_host_older(&mut self, hidden: usize, older: bool) {
        self.host_hidden = hidden;
        self.host_older = older;
        self.cursor = if hidden > 0 {
            Some(format!("ox:host-items:{hidden}"))
        } else {
            older.then(String::new)
        };
    }
    /// Anchor a finished turn's review to its final visible row, even if that
    /// row is a tool group. No additional virtual list row is needed.
    pub fn turn_change_summary(&self, row: usize) -> Option<(&str, review::ChangeSummary)> {
        let turn = self.row(row)?.turn()?;
        if self.active_turn() == Some(turn) || self.row(row + 1).and_then(Row::turn) == Some(turn) {
            return None;
        }
        Some((turn, self.reviews.get(turn)?.change_summary()?))
    }

    /// Compute the latest finished turn's typed [`crate::mission_control::MissionDiffSummary`]
    /// and whether that finished turn includes screenshots.
    ///
    /// Projected only once a turn has completed (`last_result` or `last_finished`) so
    /// streaming mid-turn file-change deltas do not churn `Change::Session` catalog frames.
    pub(crate) fn mission_diff_and_screenshots(
        &self,
        override_result: Option<&crate::host_protocol::SessionResult>,
    ) -> (Option<crate::mission_control::MissionDiffSummary>, bool) {
        let Some(finished_turn) = override_result
            .or(self.last_result.as_ref())
            .map(|r| r.turn.as_str())
            .or_else(|| self.last_finished())
            .filter(|t| !t.is_empty())
        else {
            return (None, false);
        };
        let review_summary = self
            .reviews
            .get(finished_turn)
            .and_then(review::TurnReview::change_summary);

        let diff_summary = review_summary
            .map(|summary| crate::mission_control::MissionDiffSummary {
                files: summary.files,
                additions: summary.added,
                deletions: summary.removed,
            })
            .or_else(|| {
                let mut paths = std::collections::HashSet::new();
                let (mut additions, mut deletions) = (0usize, 0usize);
                for (key, entry) in &self.entries {
                    if key.turn != finished_turn {
                        continue;
                    }
                    if let item::Item::FileChange { changes, .. } = &entry.item {
                        for change in changes {
                            if !change.path.trim().is_empty() {
                                paths.insert(change.path.as_str());
                            }
                            let (a, r) = change.diff_stats();
                            additions += a;
                            deletions += r;
                        }
                    }
                }
                let candidate = crate::mission_control::MissionDiffSummary {
                    files: paths.len(),
                    additions,
                    deletions,
                };
                candidate.is_non_empty().then_some(candidate)
            });

        let has_image_path = |path: &str| {
            let lower = path.trim().to_ascii_lowercase();
            lower.ends_with(".png")
                || lower.ends_with(".webp")
                || lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
        };
        let has_screenshots = self.entries.iter().any(|(key, entry)| {
            if key.turn != finished_turn {
                return false;
            }
            match &entry.item {
                item::Item::UserMessage { content, .. } => content
                    .iter()
                    .any(|c| c.path.as_deref().is_some_and(has_image_path)),
                item::Item::McpToolCall { status, tool, .. }
                | item::Item::ToolCall { status, tool } => {
                    status != "failed" && tool.to_ascii_lowercase().contains("screenshot")
                }
                item::Item::AgentMessage { text, .. } => {
                    text.contains(".png)") || text.contains(".webp)")
                }
                _ => false,
            }
        });

        (diff_summary, has_screenshots)
    }

    pub(crate) fn remeasure_turn_end(&mut self, turn: &str) {
        if let Some(index) = self.order.iter().rposition(|row| row.turn() == Some(turn)) {
            self.remeasure.insert(self.front + index as i64);
        }
    }

    pub(crate) fn set_active_turn(&mut self, turn: Option<String>) {
        if self.active_turn != turn {
            self.clear_output_rate();
            for affected in [self.active_turn.take(), turn.clone()]
                .into_iter()
                .flatten()
            {
                if self
                    .reviews
                    .get(&affected)
                    .and_then(review::TurnReview::change_summary)
                    .is_some()
                {
                    self.remeasure_turn_end(&affected);
                }
            }
            self.active_turn = turn;
        }
    }

    pub fn row_index(&self, key: &ItemKey) -> Option<usize> {
        usize::try_from(self.entries.get(key)?.position - self.front).ok()
    }
    /// Whether a copy of this item made at `revision` differs from it only by
    /// suffix appends since then.
    pub(crate) fn only_appended_since(entry: &Entry, revision: u64) -> bool {
        entry.appending_since <= revision && revision <= entry.revision
    }
    pub fn entry(&self, key: &ItemKey) -> Option<&Entry> {
        self.entries.get(key)
    }
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
    pub fn prepended(&self) -> usize {
        self.prepended
    }
    fn item_log(&self) -> std::sync::MutexGuard<'_, ItemLog> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// See [`ItemLog::stamp`].
    pub(crate) fn items_stamp(&self) -> u64 {
        self.item_log().stamp
    }
    /// The items that changed, or were added at the end, since the reader saw
    /// `stamp`. `None` when that is not known and the reader has to compare every
    /// item. Calling this again with the stamp it had before returns the same.
    pub(crate) fn items_changed_since(&self, stamp: u64) -> Option<Vec<ItemKey>> {
        let log = self.item_log();
        if stamp == 0 {
            None
        } else if stamp == log.stamp {
            Some(Vec::new())
        } else if stamp == log.read && !log.reshaped {
            Some(log.changed.clone())
        } else {
            None
        }
    }
    /// The reader's copy now matches. Later changes are listed from here.
    pub(crate) fn items_read(&self) {
        let mut log = self.item_log();
        log.read = log.stamp;
        log.changed.clear();
        log.reshaped = false;
    }
    /// How many user messages carry exactly this text and these attachments (a local
    /// file by its path, anything else as `None`). A client compares it before and after
    /// a send it could not confirm to see whether the host took the message.
    pub fn user_messages(&self, text: &str, attachments: &[Option<String>]) -> usize {
        self.entries
            .values()
            .filter(|e| says(e, text, attachments))
            .count()
    }
    /// The last item held, which every item that arrives later comes after.
    pub fn last_key(&self) -> Option<ItemKey> {
        self.entries
            .iter()
            .max_by_key(|(_, e)| e.position)
            .map(|(key, _)| key.clone())
    }
    /// [`Self::user_messages`] after the item `mark`, or `None` when that item is not
    /// held: a reader can then tell a send arriving from an older copy of it, whatever
    /// part of the thread it holds.
    pub fn user_messages_after(
        &self,
        mark: &ItemKey,
        text: &str,
        attachments: &[Option<String>],
    ) -> Option<usize> {
        let at = self.entries.get(mark)?.position;
        Some(
            self.entries
                .values()
                .filter(|e| e.position > at && says(e, text, attachments))
                .count(),
        )
    }
    pub fn is_guardian_review(&self) -> bool {
        self.guardian_review
    }

    pub fn empty_guardian_history(&self) -> bool {
        self.guardian_review
            && self.is_ready()
            && !self.is_loading()
            && self.error().is_none()
            && !self.has_older()
            && self.active_turn().is_none()
            && self.is_empty()
    }
    pub fn guardian_history_notice(&self) -> Option<&'static str> {
        if !self.guardian_review || !self.is_empty() || self.error().is_some() || self.has_older() {
            return None;
        }
        if self.is_loading() || !self.is_ready() {
            return Some("Loading review history…");
        }
        if self.active_turn().is_some() {
            return Some("Review in progress. The decision will appear here.");
        }
        self.empty_guardian_history()
            .then_some("This review has no recorded decision.")
    }

    pub(crate) fn oldest_paged_turn(&self) -> Option<&str> {
        self.oldest_paged_turn.as_deref()
    }

    pub fn is_ready(&self) -> bool {
        self.ready && self.verified
    }
    pub fn is_loading(&self) -> bool {
        self.loading
    }
    /// A replica asked the host for the page before its first item and waits for it.
    pub fn is_paging(&self) -> bool {
        self.host_paging
    }
    pub fn older_cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }
    pub fn has_older(&self) -> bool {
        self.cursor.is_some()
    }
    /// The last turn ended because the user stopped it.
    pub fn interrupted(&self) -> bool {
        self.interrupted
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn command_notice(&self) -> Option<&str> {
        self.command_notice.as_deref()
    }
    /// A full read can also contain new activity still on the wire. A load-older
    /// request only owns the turns before its previous page's exclusive boundary.
    pub(crate) fn trim_full_history_to_cursor(&self, page: &mut TurnPage) -> io::Result<()> {
        if self.has_older() {
            let boundary = page.data.iter()
                .position(|turn| Some(&turn.id) == self.oldest_paged_turn.as_ref())
                .ok_or_else(|| io::Error::other("Codex history changed before the previous page. Reconnect to reload the session."))?;
            page.data.drain(..=boundary);
        }
        Ok(())
    }

    pub(crate) fn clear_cursors(&mut self) {
        self.cursors.clear();
    }

    pub(crate) fn add_history(&mut self, mut page: TurnPage) -> io::Result<()> {
        if self.guardian_review {
            for row in page.data.iter_mut().flat_map(|turn| &mut turn.items) {
                crate::codex::guardian::format_decision(&mut row.item);
            }
        }
        self.item_log().reshape();
        let already_open = self.ready;
        self.loading = false;
        self.ready = true;
        self.error = None;
        // Codex orders the turns newest first, but items inside a turn oldest first.
        // Reverse just the items when prepending. Live items received during the request win.
        let mut added = 0;
        let buffered = std::mem::take(&mut self.before_resume);
        if !already_open {
            // The first page is authoritative for the running turn. A stale id from an earlier
            // session must not survive a reopen; live events replayed below still apply.
            self.active_turn = page
                .data
                .iter()
                .find(|t| t.status == "inProgress")
                .map(|t| t.id.clone());
        }
        // A resume and its first page can both arrive after stream notifications.
        // The page is authoritative for the turns and items it includes.
        let mut snapshot_turns = HashSet::new();
        let mut snapshot_items = HashSet::new();
        for turn in &page.data {
            self.reviews.turn(&turn.id, true);
        }
        if !already_open {
            self.reviews
                .initial_history_order(page.data.iter().map(|t| t.id.as_str()));
        }
        if page.next_cursor.is_none() {
            self.oldest_paged_turn = None;
        } else if !already_open || !page.data.is_empty() {
            self.oldest_paged_turn = page.data.last().map(|turn| turn.id.clone());
        }
        for turn in page.data {
            let review = self.reviews.turn(&turn.id, true);
            for row in &turn.items {
                review.observe_item(&row.id, &row.item, true);
            }
            if !buffered.is_empty() {
                snapshot_turns.insert(turn.id.clone());
            }
            for row in turn.items.into_iter().rev() {
                if row.item.is_blank_reasoning() {
                    // A blank history item cannot account for any buffered text.
                    continue;
                }
                let key = ItemKey {
                    turn: turn.id.clone(),
                    item: row.id,
                };
                if !buffered.is_empty() {
                    snapshot_items.insert(key.clone());
                }
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.entries.entry(key.clone())
                {
                    let tool = is_tool(&row.item);
                    let join = tool
                        && matches!(self.order.front(), Some(Row::Tools(group))
                        if group.front().is_some_and(|other| other.turn == key.turn));
                    if join {
                        if let Some(Row::Tools(group)) = self.order.front_mut() {
                            group.push_front(key);
                        }
                        self.remeasure.insert(self.front);
                    } else {
                        self.front -= 1;
                        added += 1;
                        self.order.push_front(if tool {
                            Row::Tools(VecDeque::from([key]))
                        } else {
                            Row::Message(key)
                        });
                    }
                    entry.insert(Entry {
                        item: row.item,
                        revision: 0,
                        output: String::new(),
                        position: self.front,
                        appending_since: 0,
                    });
                }
            }
        }
        for event in buffered {
            use crate::codex::activity::Change;
            let in_snapshot = match &event.change {
                Change::TurnStarted => snapshot_turns.contains(&event.turn),
                Change::TurnCompleted { .. } => false,
                Change::Item { row, completed } => {
                    !completed
                        && snapshot_items.contains(&ItemKey {
                            turn: event.turn.clone(),
                            item: row.id.clone(),
                        })
                }
                Change::Delta { item, target, .. } => {
                    !matches!(target, crate::codex::activity::Target::File)
                        && snapshot_items.contains(&ItemKey {
                            turn: event.turn.clone(),
                            item: item.clone(),
                        })
                }
            };
            if !in_snapshot {
                self.apply_activity(event);
            }
        }
        if already_open {
            self.prepended += added;
        }
        self.cursor = page.next_cursor;
        if let Some(cursor) = &self.cursor
            && !self.cursors.insert(cursor.clone())
        {
            self.cursor = None;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Codex repeated a history cursor",
            ));
        }
        Ok(())
    }

    /// Merge a fresh newest-first tail page into a natively-held live thread
    /// without discarding older pages the user already paged in. Falls back to
    /// replacing the transcript only if the new tail no longer overlaps any
    /// loaded turn and older pages still exist behind it (avoiding a silent gap).
    pub(crate) fn merge_native_tail(&mut self, mut page: TurnPage) -> io::Result<()> {
        if self.guardian_review {
            for row in page.data.iter_mut().flat_map(|turn| &mut turn.items) {
                crate::codex::guardian::format_decision(&mut row.item);
            }
        }
        let overlaps = page.data.iter().any(|turn| {
            self.entries.keys().any(|key| key.turn == turn.id)
                || self.reviews.get(&turn.id).is_some()
        });
        if !overlaps && !self.entries.is_empty() && page.next_cursor.is_some() {
            let guardian = self.guardian_review;
            let native_live = self.native_live;
            let native_next = self.native_next;
            let read_updated = self.read_updated;
            let loaded_updated = self.loaded_updated;
            let old_len = self.len();
            *self = Self::default();
            self.guardian_review = guardian;
            self.native_live = native_live;
            self.native_next = native_next;
            self.read_updated = read_updated;
            self.loaded_updated = loaded_updated;
            self.verified = true;
            self.add_history(page)?;
            self.host_history_replaced(old_len);
            return Ok(());
        }
        self.loading = false;
        self.ready = true;
        self.error = None;
        self.active_turn = page
            .data
            .iter()
            .find(|t| t.status == "inProgress")
            .map(|t| t.id.clone());
        for turn in page.data.into_iter().rev() {
            self.reviews.turn(&turn.id, false);
            for row in turn.items {
                if row.item.is_blank_reasoning() {
                    continue;
                }
                let key = ItemKey {
                    turn: turn.id.clone(),
                    item: row.id.clone(),
                };
                if self
                    .entries
                    .get(&key)
                    .is_some_and(|old| old.item == row.item)
                {
                    continue;
                }
                // Treat each polled item as an authoritative snapshot so changed
                // content in an inProgress turn replaces the prior entry in place.
                self.observe_item(turn.id.clone(), row.id, row.item, true, None);
            }
        }
        Ok(())
    }
}

fn is_tool(item: &Item) -> bool {
    matches!(
        item,
        Item::CommandExecution { .. }
            | Item::FileChange { .. }
            | Item::AgentOperation { .. }
            | Item::McpToolCall { .. }
            | Item::ToolCall { .. }
            | Item::WebSearch { .. }
            | Item::Unknown { .. }
    )
}

impl Transcript {
    pub fn access(&self) -> Option<crate::codex::access::Access> {
        self.access
    }
    pub fn unread(&self) -> bool {
        self.unread
    }
    pub fn active_turn(&self) -> Option<&str> {
        self.active_turn.as_deref()
    }
    pub fn last_finished(&self) -> Option<&str> {
        self.last_finished.as_deref()
    }
    pub(crate) fn update_goal(&mut self, turn: Option<String>, complete: bool) {
        // Resuming a thread also sends a turn-less snapshot of its current goal.
        // It establishes the baseline without announcing a historical result.
        if complete && !self.goal_complete && turn.is_some() {
            self.goal_reached_turn = turn;
        }
        self.goal_complete = complete;
    }
    pub(crate) fn finished_goal(&self) -> bool {
        !self.interrupted
            && self.goal_reached_turn.is_some()
            && self.goal_reached_turn == self.last_finished
    }

    pub(crate) fn replace_reviews(&mut self, reviews: review::Reviews) {
        let changed: HashSet<String> = self
            .reviews
            .changed_file_turns(&reviews)
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.remeasure_changed_file_turns(&changed);
        self.reviews = reviews;
    }

    pub(crate) fn apply_reviews_patch(&mut self, patch: serde_json::Value) {
        let changed = self.reviews.apply_merge_patch(patch);
        self.remeasure_changed_file_turns(&changed);
    }

    fn remeasure_changed_file_turns(&mut self, changed: &HashSet<String>) {
        if !changed.is_empty() {
            let mut ends = HashMap::<&str, i64>::new();
            for (key, entry) in &self.entries {
                if !changed.contains(key.turn.as_str()) {
                    continue;
                }
                let end = ends.entry(&key.turn).or_insert(entry.position);
                *end = (*end).max(entry.position);
                if matches!(entry.item, Item::FileChange { .. }) {
                    self.remeasure.insert(entry.position);
                }
            }
            self.remeasure.extend(ends.into_values());
        }
    }

    pub(crate) fn take_remeasure(&mut self) -> Vec<usize> {
        self.remeasure
            .drain()
            .map(|position| (position - self.front) as usize)
            .collect()
    }

    fn live_entry(&mut self, key: ItemKey, make: impl FnOnce() -> Item) -> &mut Entry {
        // Every caller creates the entry at the end or goes on to change it.
        self.item_log().touch(&key);
        let entry = self.entries.entry(key.clone()).or_insert_with(|| {
            let item = make();
            if self.order.back().and_then(Row::turn) == Some(key.turn.as_str())
                && self.active_turn.as_deref() != Some(key.turn.as_str())
                && self
                    .reviews
                    .get(&key.turn)
                    .and_then(review::TurnReview::change_summary)
                    .is_some()
            {
                self.remeasure
                    .insert(self.front + self.order.len() as i64 - 1);
            }
            if is_tool(&item) {
                if let Some(Row::Tools(group)) = self.order.back_mut()
                    && group.back().is_some_and(|k| k.turn == key.turn)
                {
                    group.push_back(key);
                } else {
                    self.order.push_back(Row::Tools(VecDeque::from([key])));
                }
            } else {
                self.order.push_back(Row::Message(key));
            }
            Entry {
                item,
                revision: 0,
                output: String::new(),
                position: self.front + self.order.len() as i64 - 1,
                appending_since: 0,
            }
        });
        self.remeasure.insert(entry.position);
        entry
    }

    pub(crate) fn apply_activity(&mut self, event: crate::codex::activity::Activity) {
        use crate::codex::activity::Change;
        match event.change {
            Change::TurnStarted => {
                self.interrupted = false;
                self.reviews.turn(&event.turn, false);
                if self.last_finished.as_deref() != Some(event.turn.as_str()) {
                    self.set_active_turn(Some(event.turn));
                }
            }
            Change::TurnCompleted { error, interrupted } => {
                self.pending_sources.clear();
                self.pending_summaries
                    .retain(|key, _| key.turn != event.turn);
                if self.active_turn.as_ref() == Some(&event.turn) {
                    self.set_active_turn(None);
                }
                self.interrupted = interrupted || self.stop_requested.as_ref() == Some(&event.turn);
                self.stop_requested = None;
                self.record_result(&event.turn, error.is_some(), self.interrupted);
                self.last_finished = Some(event.turn);
                if let Some(error) = error {
                    self.error = Some(error);
                }
            }
            Change::Item { mut row, completed } => {
                if let Item::UserMessage { content, source } = &mut row.item
                    && !self.entries.contains_key(&ItemKey {
                        turn: event.turn.clone(),
                        item: row.id.clone(),
                    })
                    && let Some(text) = content.iter().find_map(|part| part.text.as_deref())
                    && let Some(i) = self
                        .pending_sources
                        .iter()
                        .position(|(sent, _)| sent == text)
                    && let Some((_, sender)) = self.pending_sources.remove(i)
                {
                    source.get_or_insert(sender);
                }
                self.observe_item(event.turn, row.id, row.item, completed, None)
            }
            Change::Delta { item, target, text } => {
                self.observe_delta(event.turn, item, target, text)
            }
        }
    }
    pub(crate) fn record_result(&mut self, turn: &str, failed: bool, stopped: bool) {
        self.live_result = Some(turn.into());
        if self.last_result.as_ref().is_none_or(|r| r.turn != turn) {
            let outcome = if stopped {
                SessionOutcome::Stopped
            } else if failed {
                SessionOutcome::Failed
            } else {
                SessionOutcome::Completed
            };
            let completed_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            self.last_result = Some(SessionResult {
                turn: turn.into(),
                completed_at,
                outcome,
            });
        }
    }
    pub(crate) fn observe_item(
        &mut self,
        turn: String,
        id: String,
        mut item: Item,
        completed: bool,
        output: Option<String>,
    ) {
        if self.guardian_review && completed {
            crate::codex::guardian::format_decision(&mut item);
        }
        let key = ItemKey { turn, item: id };
        if !matches!(item, Item::AgentMessage { .. })
            && self.active_turn() == Some(key.turn.as_str())
            && !self.entries.contains_key(&key)
        {
            self.clear_output_rate();
        }
        if item.is_blank_reasoning() {
            if completed {
                self.pending_summaries.remove(&key);
            }
            // A blank completion can follow a streamed public summary. Keep
            // the text already displayed and sent to replicas.
            return;
        }
        if matches!(item, Item::Reasoning { .. }) {
            self.pending_summaries.remove(&key);
        }
        if matches!(item, Item::FileChange { .. }) && self.active_turn() != Some(&key.turn) {
            self.remeasure_turn_end(&key.turn);
        }
        self.reviews
            .turn(&key.turn, false)
            .observe_item(&key.item, &item, false);
        let output_key = output.as_ref().map(|_| key.clone());
        self.item_log().touch(&key);
        if completed && let Some(entry) = self.entries.get_mut(&key) {
            self.remeasure.insert(entry.position);
            if let Item::UserMessage { source, content } = &mut item
                && source.is_none()
                && let Item::UserMessage {
                    source: previous,
                    content: old,
                } = &entry.item
                && old == content
            {
                *source = *previous;
            }
            entry.item = item;
            entry.revision += 1;
            entry.appending_since = entry.revision;
        } else {
            self.live_entry(key, || item);
        }
        if let Some((key, text)) = output_key.zip(output)
            && let Some(entry) = self.entries.get_mut(&key)
        {
            entry.output = text;
            entry.revision += 1;
            entry.appending_since = entry.revision;
        }
    }
    pub(crate) fn apply_live_activity(&mut self, event: crate::codex::activity::Activity) {
        use crate::codex::activity::Change;
        if let Change::Delta { item, target, text } = &event.change {
            self.measure_delta(&event.turn, item, *target, text, Instant::now());
        }
        self.apply_activity(event);
    }

    pub(crate) fn observe_live_delta(
        &mut self,
        turn: String,
        item: String,
        target: DeltaTarget,
        text: String,
    ) {
        self.measure_delta(&turn, &item, target, &text, Instant::now());
        self.observe_delta(turn, item, target, text);
    }

    pub(crate) fn measure_delta(
        &mut self,
        turn: &str,
        item: &str,
        target: DeltaTarget,
        text: &str,
        now: Instant,
    ) -> bool {
        if self.active_turn() != Some(turn) || text.is_empty() {
            return false;
        }
        if !matches!(target, DeltaTarget::Agent) {
            self.clear_output_rate();
            return false;
        }
        if self
            .output_stream
            .as_ref()
            .is_none_or(|stream| !stream.continues(turn, item, now))
        {
            self.output_stream = Some(Box::new(Stream::new(turn, item, now)));
        }
        self.output_stream
            .as_mut()
            .expect("live output stream")
            .observe(text, now)
    }

    fn is_output_tail(&self, sample: &Sample) -> bool {
        self.active_turn() == Some(sample.turn.as_str())
            && !self.loading
            && self.error.is_none()
            && matches!(self.order.back(), Some(Row::Message(key))
                if key.turn == sample.turn && key.item == sample.item
                    && self.entry(key).is_some_and(|entry| matches!(entry.item, Item::AgentMessage { .. })))
    }

    pub(crate) fn take_output_sample(&mut self, now: Instant) -> Option<Sample> {
        let sample = self.output_stream.as_mut()?.take(now)?;
        self.is_output_tail(&sample).then_some(sample)
    }

    pub(crate) fn receive_output_sample(&mut self, sample: Sample, now: Instant) -> bool {
        if self.host_based && self.is_output_tail(&sample) {
            self.output_reading = Some(Box::new(Reading::received(sample, now)));
            true
        } else {
            false
        }
    }

    pub(crate) fn clear_output_rate(&mut self) {
        self.output_stream = None;
        self.output_reading = None;
    }

    pub(crate) fn output_rate(&self, now: Instant) -> Option<(Estimate, Instant)> {
        let reading = self.output_reading.as_ref()?;
        (now < reading.expires && self.is_output_tail(&reading.sample))
            .then_some((reading.sample.estimate, reading.expires))
    }

    pub(crate) fn observe_delta(
        &mut self,
        turn: String,
        item: String,
        target: DeltaTarget,
        text: String,
    ) {
        if matches!(target, DeltaTarget::Plan) {
            self.reviews.turn(&turn, false).plan_text.push_str(&text);
        }
        let key = ItemKey { turn, item };
        let initial_summary = if let DeltaTarget::Summary(index) = target
            && !self.entries.contains_key(&key)
        {
            if text.trim().is_empty() {
                let summary = self.pending_summaries.entry(key).or_default();
                append_summary(summary, index, &text);
                return;
            }
            self.pending_summaries.remove(&key).unwrap_or_default()
        } else {
            Vec::new()
        };
        let entry = self.live_entry(key, || match target {
            DeltaTarget::Agent => Item::AgentMessage {
                text: String::new(),
                is_update: false,
            },
            DeltaTarget::Plan => Item::Plan {
                text: String::new(),
            },
            DeltaTarget::Summary(_) => Item::Reasoning {
                summary: initial_summary,
            },
            DeltaTarget::Command => Item::CommandExecution {
                cwd: None,
                command: String::new(),
                status: "inProgress".into(),
                aggregated_output: None,
                exit_code: None,
            },
            DeltaTarget::File => Item::FileChange {
                status: "inProgress".into(),
                changes: Vec::new(),
            },
        });
        let appended = match (&mut entry.item, target) {
            (Item::AgentMessage { text: body, .. }, DeltaTarget::Agent)
            | (Item::Plan { text: body }, DeltaTarget::Plan) => {
                body.push_str(&text);
                true
            }
            (
                Item::CommandExecution {
                    aggregated_output, ..
                },
                DeltaTarget::Command,
            ) => {
                // The first output turns "none" into text, which is more than an append.
                let had_output = aggregated_output.is_some();
                aggregated_output
                    .get_or_insert_with(String::new)
                    .push_str(&text);
                had_output
            }
            (Item::FileChange { .. }, DeltaTarget::File) => {
                entry.output.push_str(&text);
                true
            }
            (Item::Reasoning { summary }, DeltaTarget::Summary(index)) => {
                // Extending the existing last summary part is a pure suffix append.
                // Adding a new part or editing an earlier one is more than an append.
                let tail = !summary.is_empty() && index + 1 == summary.len();
                append_summary(summary, index, &text);
                tail
            }
            _ => return,
        };
        entry.revision += 1;
        if !appended {
            entry.appending_since = entry.revision;
        }
    }

    /// Apply a host `Change::Append` on a replica without double-appending plan
    /// review text when `Change::TimelineState` already carried the updated review.
    pub(crate) fn apply_host_append(
        &mut self,
        turn: String,
        id: String,
        target: AppendTarget,
        text: String,
        revision: u64,
    ) {
        let key = ItemKey {
            turn: turn.clone(),
            item: id.clone(),
        };
        match target {
            AppendTarget::Reply => self.observe_delta(turn, id, DeltaTarget::Agent, text),
            AppendTarget::Output => self.observe_delta(turn, id, DeltaTarget::Command, text),
            AppendTarget::File => self.observe_delta(turn, id, DeltaTarget::File, text),
            AppendTarget::Thinking => {
                let index = match self.entries.get(&key).map(|e| &e.item) {
                    Some(Item::Reasoning { summary }) => summary.len().saturating_sub(1),
                    _ => 0,
                };
                self.observe_delta(turn, id, DeltaTarget::Summary(index), text);
            }
            AppendTarget::Plan => {
                let (prev_len, next_len) = {
                    let entry = self.live_entry(key.clone(), || Item::Plan {
                        text: String::new(),
                    });
                    if let Item::Plan { text: body } = &mut entry.item {
                        let prev_len = body.len();
                        body.push_str(&text);
                        (Some(prev_len), body.len())
                    } else {
                        (None, 0)
                    }
                };
                if let Some(prev_len) = prev_len {
                    match self.reviews.get(&turn) {
                        Some(review) if review.plan_text.len() == prev_len => {
                            self.reviews.turn(&turn, false).plan_text.push_str(&text);
                        }
                        Some(review)
                            if review.plan_text.len() == next_len
                                && review.plan_text.ends_with(&text) => {}
                        _ => {
                            if let Some(Item::Plan { text: body }) =
                                self.entries.get(&key).map(|e| &e.item)
                            {
                                let synced = body.clone();
                                self.reviews.turn(&turn, false).plan_text = synced;
                            }
                        }
                    }
                }
            }
        }
        self.host_revision(&key, revision);
    }
}

fn append_summary(summary: &mut Vec<String>, index: usize, text: &str) {
    if let Some(part) = summary.get_mut(index) {
        part.push_str(text);
    } else {
        summary.push(text.to_owned());
    }
}

impl Transcript {
    pub(crate) fn host_revision(&mut self, key: &ItemKey, revision: u64) {
        self.item_log().touch(key);
        if let Some(e) = self.entries.get_mut(key) {
            e.revision = revision;
            e.appending_since = revision;
        }
    }
    /// Put one item of a host's earlier page in front of everything held. The
    /// caller passes a page newest first. Rows form as they do when the same
    /// items arrive oldest first: a tool joins the tools of its turn.
    pub(crate) fn prepend_host_item(
        &mut self,
        key: ItemKey,
        item: Item,
        output: Option<String>,
        revision: u64,
    ) {
        if item.is_blank_reasoning() || self.entries.contains_key(&key) {
            return;
        }
        self.item_log().reshape();
        let tool = is_tool(&item);
        if tool
            && let Some(Row::Tools(group)) = self.order.front_mut()
            && group.front().is_some_and(|other| other.turn == key.turn)
        {
            group.push_front(key.clone());
            self.remeasure.insert(self.front);
        } else {
            self.front -= 1;
            self.prepended += 1;
            self.order.push_front(if tool {
                Row::Tools(VecDeque::from([key.clone()]))
            } else {
                Row::Message(key.clone())
            });
        }
        self.entries.insert(
            key,
            Entry {
                item,
                revision,
                output: output.unwrap_or_default(),
                position: self.front,
                appending_since: revision,
            },
        );
    }
    pub(crate) fn host_history_replaced(&mut self, previous: usize) {
        if previous > 0 {
            self.prepended = self.len().saturating_sub(previous);
        }
    }
    /// Drain all items in chronological (oldest-first) order.
    pub(crate) fn into_ordered_items(mut self) -> Vec<(ItemKey, Item, Option<String>)> {
        let mut items = Vec::with_capacity(self.entries.len());
        for row in self.order {
            match row {
                Row::Message(key) => {
                    if let Some(entry) = self.entries.remove(&key) {
                        let output = (!entry.output.is_empty()).then_some(entry.output);
                        items.push((key, entry.item, output));
                    }
                }
                Row::Tools(group) => {
                    for key in group {
                        if let Some(entry) = self.entries.remove(&key) {
                            let output = (!entry.output.is_empty()).then_some(entry.output);
                            items.push((key, entry.item, output));
                        }
                    }
                }
            }
        }
        items
    }
    /// Prepend an earlier chronological (oldest-first) page of items in front of
    /// what this transcript already holds, updating turn reviews and viewport
    /// prepended count. When a backscan cap split a `tool_use` from its later
    /// `tool_result` across pages, reconcile the existing entry instead of leaving
    /// a duplicate `inProgress` row.
    pub(crate) fn prepend_history_page(&mut self, items: Vec<(ItemKey, Item, Option<String>)>) {
        if items.is_empty() {
            return;
        }
        let mut to_prepend = Vec::with_capacity(items.len());
        for (key, item, output) in items {
            if is_in_progress_tool(&item) && self.reconcile_split_tool(&key.item, &item) {
                continue;
            }
            to_prepend.push((key, item, output));
        }
        if to_prepend.is_empty() {
            return;
        }
        // Reviews keep turns newest-first; register older turns newest-first so they
        // append behind already-loaded turns.
        for (key, _, _) in to_prepend.iter().rev() {
            self.reviews.turn(&key.turn, true);
        }
        for (key, item, _) in &to_prepend {
            self.reviews
                .turn(&key.turn, true)
                .observe_item(&key.item, item, true);
        }
        for (key, item, output) in to_prepend.into_iter().rev() {
            self.prepend_host_item(key, item, output, 0);
        }
    }

    /// If `item_id` is already present in a newer page (e.g. a fallback `"Tool result"`
    /// whose `tool_use` fell across the backscan cap), upgrade that entry with the
    /// tool's real name/command while preserving its completed status and output.
    fn reconcile_split_tool(&mut self, item_id: &str, incoming: &Item) -> bool {
        let Some(existing_key) = self.entries.keys().find(|k| k.item == item_id).cloned() else {
            return false;
        };
        let Some(entry) = self.entries.get_mut(&existing_key) else {
            return false;
        };
        if let Item::ToolCall { tool, status } = &entry.item
            && tool == "Tool result"
        {
            let status = status.clone();
            let output = (!entry.output.is_empty()).then(|| entry.output.clone());
            let mut upgraded = incoming.clone();
            match &mut upgraded {
                Item::CommandExecution {
                    status: s,
                    aggregated_output,
                    ..
                } => {
                    *s = status;
                    if aggregated_output.is_none() {
                        *aggregated_output = output;
                    }
                }
                Item::FileChange { status: s, .. }
                | Item::AgentOperation { status: s, .. }
                | Item::McpToolCall { status: s, .. }
                | Item::ToolCall { status: s, .. } => *s = status,
                _ => {}
            }
            entry.item = upgraded;
            entry.revision += 1;
            entry.appending_since = entry.revision;
            self.remeasure.insert(entry.position);
            self.item_log().reshape();
        }
        true
    }
}

fn is_in_progress_tool(item: &Item) -> bool {
    match item {
        Item::CommandExecution { status, .. }
        | Item::FileChange { status, .. }
        | Item::AgentOperation { status, .. }
        | Item::McpToolCall { status, .. }
        | Item::ToolCall { status, .. } => status == "inProgress",
        _ => false,
    }
}

/// Sort and merge row indices into contiguous `start..end` ranges within `0..len`.
///
/// Virtualized lists rebuild layout metadata once per `remeasure_items` call, so merging
/// neighbouring indices turns an O(N²) per-row loop into a single range call per run.
pub fn coalesce_ranges(mut indices: Vec<usize>, len: usize) -> Vec<std::ops::Range<usize>> {
    indices.retain(|&index| index < len);
    indices.sort_unstable();
    let mut ranges = Vec::new();
    let mut iter = indices.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start + 1;
        while let Some(next) = iter.next_if(|&index| index <= end) {
            end = end.max(next + 1);
        }
        ranges.push(start..end);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::{activity::Activity, names::Notice};
    use serde_json::json;

    #[test]
    fn turn_change_summary_occurs_only_at_the_finished_turn_end() {
        let mut transcript = Transcript::default();
        let mut put = |turn: &str, key: &str, item| {
            transcript.observe_item(turn.into(), key.into(), item, true, None);
        };
        put(
            "first",
            "edit",
            Item::FileChange {
                changes: vec![item::FileChange::new("a.rs", "+text\n")],
                status: "completed".into(),
            },
        );
        put(
            "first",
            "reply",
            Item::AgentMessage {
                text: "Done".into(),
                is_update: false,
            },
        );
        put(
            "second",
            "edit",
            Item::FileChange {
                changes: vec![item::FileChange::new("b.rs", "")],
                status: "completed".into(),
            },
        );
        transcript.set_active_turn(Some("second".into()));
        assert!(transcript.turn_change_summary(0).is_none());
        assert_eq!(
            transcript.turn_change_summary(1).map(|(id, _)| id),
            Some("first")
        );
        assert!(transcript.turn_change_summary(2).is_none());
        let _ = transcript.take_remeasure();

        transcript.set_active_turn(None);
        assert_eq!(transcript.take_remeasure(), vec![2]);
        let (id, summary) = transcript.turn_change_summary(2).unwrap();
        assert_eq!(id, "second");
        assert!(summary.partial);
    }

    #[test]
    fn summaries_only_take_up_space_when_text_arrives() {
        let mut transcript = Transcript::default();
        let item = |notice, id, summary| {
            Activity::decode(
                notice,
                json!({"threadId":"t","turnId":"turn","item":{
                    "id":id,"type":"reasoning","summary":summary,"content":["private"]
                }}),
            )
            .unwrap()
        };
        let delta = |notice, index, text| {
            Activity::decode(
                notice,
                json!({"threadId":"t","turnId":"turn","itemId":"visible",
                    "summaryIndex":index,"delta":text}),
            )
            .unwrap()
        };
        transcript.apply_activity(item(Notice::Started, "visible", json!([])));
        transcript.apply_activity(delta(Notice::ReasoningPart, 0, ""));
        transcript.apply_activity(delta(Notice::ReasoningSummary, 0, " "));
        transcript.apply_activity(item(Notice::Completed, "hidden", json!(["\n"])));
        assert!(transcript.is_empty());
        transcript.apply_activity(delta(Notice::ReasoningPart, 1, ""));
        transcript.apply_activity(delta(Notice::ReasoningSummary, 1, "Checking"));
        transcript.apply_activity(delta(Notice::ReasoningSummary, 1, " the tests"));
        transcript.apply_activity(item(Notice::Completed, "visible", json!([])));
        assert_eq!(transcript.len(), 1);
        let Some(Row::Message(key)) = transcript.row(0) else {
            panic!("expected a reasoning row");
        };
        assert!(matches!(&transcript.entry(key).unwrap().item,
            Item::Reasoning { summary } if summary == &[" ", "Checking the tests"]));
    }

    #[test]
    fn blank_history_summary_leaves_buffered_public_text_visible() {
        let mut transcript = Transcript::default();
        transcript.before_resume.push(
            Activity::decode(
                Notice::ReasoningSummary,
                json!({"threadId":"t","turnId":"turn","itemId":"r","delta":"Reviewing"}),
            )
            .unwrap(),
        );
        transcript
            .add_history(
                serde_json::from_value(json!({"data":[{"id":"turn","status":"inProgress","items":[
                    {"id":"r","type":"reasoning","summary":[],"content":["private"]},
                    {"id":"blank","type":"reasoning","summary":["  "]},
                    {"id":"old","type":"reasoning","summary":["Earlier progress"]}
                ]}]}))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(transcript.len(), 2);
        let Some(Row::Message(key)) = transcript.row(1) else {
            panic!("expected a reconstructed reasoning row");
        };
        assert_eq!(key.item, "r");
        assert!(matches!(&transcript.entry(key).unwrap().item,
            Item::Reasoning { summary } if summary == &["Reviewing"]));
    }

    #[test]
    fn only_live_terminal_events_record_a_result() {
        let mut t = Transcript::default();
        t.add_history(
            serde_json::from_value(
                json!({"data":[{"id":"history","status":"completed","items":[]}]}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(t.last_result.is_none());
        let terminal = |turn, status| {
            Activity::decode(
                Notice::TurnCompleted,
                json!({"threadId":"a","turn":{"id":turn,"status":status}}),
            )
            .unwrap()
        };
        for (turn, status, outcome) in [
            ("one", "completed", SessionOutcome::Completed),
            ("two", "failed", SessionOutcome::Failed),
            ("three", "interrupted", SessionOutcome::Stopped),
        ] {
            t.apply_activity(terminal(turn, status));
            let result = t.last_result.clone().unwrap();
            assert_eq!(result.turn, turn);
            assert_eq!(result.outcome, outcome);
            assert!(result.completed_at > 0);
            t.apply_activity(terminal(turn, status));
            assert_eq!(t.last_result, Some(result));
        }
    }

    #[test]
    fn resume_with_live_activity_retains_one_copy_and_remeasures_the_correct_row() {
        let mut t = Transcript::default();
        let delta = |id, text| {
            Activity::decode(
                Notice::Text,
                json!({"threadId":"a","turnId":"new","itemId":id,"delta":text}),
            )
            .unwrap()
        };
        t.before_resume
            .extend([delta("one", "hello"), delta("two", "world")]);
        t.add_history(serde_json::from_value(json!({"data":[{"id":"new","status":"inProgress","items":[{"id":"one","type":"agentMessage","text":"hello"}]}],"nextCursor":"older"})).unwrap()).unwrap();
        assert_eq!(t.active_turn(), Some("new"));
        assert_eq!(t.len(), 2);
        assert_eq!(t.take_remeasure(), vec![1]);
        t.apply_activity(delta("one", "!"));
        t.add_history(serde_json::from_value(json!({"data":[{"id":"older","status":"completed","items":[{"id":"one","type":"agentMessage","text":"prior"}]}]})).unwrap()).unwrap();
        assert_eq!(t.take_remeasure(), vec![1]);
        let Row::Message(key) = t.row(1).unwrap() else {
            panic!("missing first live message")
        };
        assert!(
            matches!(&t.entry(key).unwrap().item,Item::AgentMessage{text,..} if text=="hello!")
        );
        let Row::Message(key) = t.row(2).unwrap() else {
            panic!("missing second live message")
        };
        assert!(matches!(&t.entry(key).unwrap().item,Item::AgentMessage{text,..} if text=="world"));
    }

    #[test]
    fn reopen_reconciles_active_turn_with_the_first_snapshot() {
        let page = |turns: serde_json::Value| -> TurnPage {
            serde_json::from_value(json!({"data": turns})).unwrap()
        };
        let mut t = Transcript {
            active_turn: Some("stale".into()),
            ..Default::default()
        };
        t.add_history(page(json!([
            {"id":"done","status":"completed","items":[]}
        ])))
        .unwrap();
        assert_eq!(t.active_turn(), None);

        t.active_turn = Some("stale".into());
        t.ready = false;
        t.add_history(page(json!([
            {"id":"live","status":"inProgress","items":[]},
            {"id":"done","status":"completed","items":[]}
        ])))
        .unwrap();
        assert_eq!(t.active_turn(), Some("live"));

        // A later page of older history must not touch the running turn.
        t.add_history(page(json!([
            {"id":"older","status":"completed","items":[]}
        ])))
        .unwrap();
        assert_eq!(t.active_turn(), Some("live"));
    }

    #[test]
    fn prepend_history_page_reconciles_split_inprogress_tool_with_fallback_result() {
        let mut t = Transcript::default();
        // Newer page had a tool_result whose tool_use fell across the backscan cap.
        t.observe_item(
            "t-new".into(),
            "toolu_1".into(),
            Item::ToolCall {
                tool: "Tool result".into(),
                status: "completed".into(),
            },
            true,
            Some("ok\n".into()),
        );
        t.prepend_history_page(vec![(
            ItemKey {
                turn: "t-old".into(),
                item: "toolu_1".into(),
            },
            Item::CommandExecution {
                cwd: None,
                command: "cargo test".into(),
                status: "inProgress".into(),
                aggregated_output: None,
                exit_code: None,
            },
            None,
        )]);
        assert_eq!(t.len(), 1, "must not leave a duplicate inProgress row");
        let existing = t
            .entry(&ItemKey {
                turn: "t-new".into(),
                item: "toolu_1".into(),
            })
            .unwrap();
        assert!(matches!(
            &existing.item,
            Item::CommandExecution {
                command,
                status,
                aggregated_output,
                ..
            } if command == "cargo test"
                && status == "completed"
                && aggregated_output.as_deref() == Some("ok\n")
        ));
    }

    #[test]
    fn merge_native_tail_preserves_older_pages_and_updates_tail_incrementally() {
        use crate::codex::{
            history::{Turn, TurnPage},
            items::ThreadItem,
        };
        let msg = |id: &str, text: &str| ThreadItem {
            id: id.into(),
            item: Item::AgentMessage {
                text: text.into(),
                is_update: false,
            },
            questions: vec![],
        };
        let mut t = Transcript::default();
        t.add_history(TurnPage {
            data: vec![Turn {
                id: "t2".into(),
                status: "inProgress".into(),
                items: vec![msg("m2", "working")],
            }],
            next_cursor: Some("c1".into()),
        })
        .unwrap();
        // User scrolls up and pages in t1.
        t.add_history(TurnPage {
            data: vec![Turn {
                id: "t1".into(),
                status: "completed".into(),
                items: vec![msg("m1", "earlier")],
            }],
            next_cursor: Some("c0".into()),
        })
        .unwrap();
        assert_eq!(t.prepended(), 1);
        assert_eq!(t.older_cursor(), Some("c0"));

        // Native live refresh arrives while t2 is still inProgress with updated text.
        t.merge_native_tail(TurnPage {
            data: vec![Turn {
                id: "t2".into(),
                status: "inProgress".into(),
                items: vec![msg("m2", "working harder")],
            }],
            next_cursor: Some("c1".into()),
        })
        .unwrap();
        assert_eq!(t.active_turn(), Some("t2"));
        assert!(matches!(
            &t.entry(&ItemKey { turn: "t2".into(), item: "m2".into() }).unwrap().item,
            Item::AgentMessage { text, .. } if text == "working harder"
        ));

        // Next refresh completes t2 and appends brand-new t3.
        t.merge_native_tail(TurnPage {
            data: vec![
                Turn {
                    id: "t3".into(),
                    status: "completed".into(),
                    items: vec![msg("m3", "newest")],
                },
                Turn {
                    id: "t2".into(),
                    status: "completed".into(),
                    items: vec![msg("m2", "done")],
                },
            ],
            next_cursor: Some("c1".into()),
        })
        .unwrap();

        assert_eq!(t.len(), 3);
        assert_eq!(t.prepended(), 1);
        assert_eq!(t.older_cursor(), Some("c0"));
        assert!(t.active_turn().is_none());
        assert!(matches!(
            &t.entry(&ItemKey { turn: "t1".into(), item: "m1".into() }).unwrap().item,
            Item::AgentMessage { text, .. } if text == "earlier"
        ));
        assert!(matches!(
            &t.entry(&ItemKey { turn: "t2".into(), item: "m2".into() }).unwrap().item,
            Item::AgentMessage { text, .. } if text == "done"
        ));
        assert!(matches!(
            &t.entry(&ItemKey { turn: "t3".into(), item: "m3".into() }).unwrap().item,
            Item::AgentMessage { text, .. } if text == "newest"
        ));
    }

    #[test]
    fn coalesce_ranges_merges_adjacent_and_duplicate_indices_and_drops_out_of_bounds() {
        assert_eq!(
            coalesce_ranges(vec![], 10),
            Vec::<std::ops::Range<usize>>::new()
        );
        assert_eq!(
            coalesce_ranges(vec![0, 1, 2], 0),
            Vec::<std::ops::Range<usize>>::new()
        );
        assert_eq!(
            coalesce_ranges(vec![5, 2, 3, 2, 10, 7, 4, 99], 10),
            vec![2..6, 7..8]
        );
        assert_eq!(coalesce_ranges((0..100).rev().collect(), 100), vec![0..100]);
    }
}
