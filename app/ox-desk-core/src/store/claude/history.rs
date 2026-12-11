//! Build transcript and diff indexes on the journal reader. The UI installs at most eight
//! fully projected threads per delivery, then returns superseded data to the reader to drop.
use super::*;
use crate::{
    transcript::Transcript,
    usage::{TokenCounts, TokenUsage},
};
use std::{
    collections::{BTreeMap, HashSet, hash_map::Entry},
    sync::{Mutex, Weak, mpsc},
    time::Duration,
};
const THREADS_PER_BATCH: usize = 8;

/// Deduplicated per-message Claude token usage shared across journal history
/// loading, older-page paging, journal following, and live streaming.
#[derive(Clone, Debug, Default)]
pub(super) struct UsageTracker {
    by_message: BTreeMap<String, TokenCounts>,
    total: TokenCounts,
    last: Option<TokenCounts>,
}
impl UsageTracker {
    fn recompute_total(&mut self) {
        let mut total = TokenCounts::default();
        for counts in self.by_message.values() {
            total.add_assign(counts);
        }
        self.total = total;
    }
    fn update_total(&mut self, previous: Option<&TokenCounts>, next: &TokenCounts) {
        let can_adjust = |c: &TokenCounts| {
            c.total_tokens >= 0
                && c.input_tokens >= 0
                && c.output_tokens >= 0
                && c.cached_input_tokens >= 0
                && c.reasoning_output_tokens >= 0
        };
        let try_adjust = |total: &TokenCounts, prev: Option<&TokenCounts>, next: &TokenCounts| {
            let sub = |a: i64, b: i64| a.checked_sub(b).filter(|&v| v >= 0);
            let step = |cur: i64, p: i64, n: i64| sub(cur, p)?.checked_add(n);
            let (pt, pi, po, pc, pr) = prev.map_or((0, 0, 0, 0, 0), |p| {
                (
                    p.total_tokens,
                    p.input_tokens,
                    p.output_tokens,
                    p.cached_input_tokens,
                    p.reasoning_output_tokens,
                )
            });
            Some(TokenCounts {
                total_tokens: step(total.total_tokens, pt, next.total_tokens)?,
                input_tokens: step(total.input_tokens, pi, next.input_tokens)?,
                output_tokens: step(total.output_tokens, po, next.output_tokens)?,
                cached_input_tokens: step(total.cached_input_tokens, pc, next.cached_input_tokens)?,
                reasoning_output_tokens: step(
                    total.reasoning_output_tokens,
                    pr,
                    next.reasoning_output_tokens,
                )?,
            })
        };
        if previous.is_none_or(can_adjust)
            && can_adjust(next)
            && let Some(updated) = try_adjust(&self.total, previous, next)
        {
            self.total = updated;
        } else {
            self.recompute_total();
        }
    }
    pub(super) fn observe(&mut self, message_id: String, counts: TokenCounts) {
        let previous = self.by_message.insert(message_id, counts.clone());
        self.update_total(previous.as_ref(), &counts);
        self.last = Some(counts);
    }
    pub(super) fn merge_newer(&mut self, newer: Self) {
        for (id, counts) in newer.by_message {
            let previous = self.by_message.insert(id, counts.clone());
            self.update_total(previous.as_ref(), &counts);
        }
        if newer.last.is_some() {
            self.last = newer.last;
        }
    }
    pub(super) fn merge_older(&mut self, older: Self) {
        for (id, counts) in older.by_message {
            if !self.by_message.contains_key(&id) {
                self.update_total(None, &counts);
                self.by_message.insert(id, counts);
            }
        }
        if self.last.is_none() {
            self.last = older.last;
        }
    }
    pub(super) fn to_token_usage(&self, window: Option<i64>) -> Option<TokenUsage> {
        let last = self.last.clone()?;
        Some(TokenUsage {
            total: self.total.clone(),
            last,
            model_context_window: window,
        })
    }
}

/// Encode the journal's stock session ID alongside a non-zero byte offset so `load_older`
/// always reads the exact journal that produced the cursor (even across fork -> reopen).
fn encode_cursor(source_id: &str, offset: u64) -> Option<String> {
    (offset > 0).then(|| format!("{source_id}:{offset}"))
}

/// Parse a Claude history cursor into `(optional_source_stock_id, byte_offset)`.
pub(super) fn parse_cursor(cursor: &str) -> io::Result<(Option<&str>, u64)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid Claude history cursor");
    if let Some((source, offset)) = cursor.split_once(':') {
        if !wire::catalog::valid_session_id(source) {
            return Err(invalid());
        }
        let offset = offset.parse::<u64>().map_err(|_| invalid())?;
        Ok((Some(source), offset))
    } else {
        let offset = cursor.parse::<u64>().map_err(|_| invalid())?;
        Ok((None, offset))
    }
}

/// Lightweight metadata needed to lazily open and page a subagent `.jsonl` on demand.
#[derive(Clone, Debug)]
pub(super) struct ChildSource {
    pub(super) owner: String,
    /// Stock session ID whose `subagents/` directory holds this child's journal.
    pub(super) source_id: String,
    pub(super) tool: String,
    pub(super) parent_tool: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) description: Value,
}

fn child_sources(
    owner: &str,
    source_id: &str,
    chunk: &wire::catalog::Chunk,
) -> Vec<(String, ChildSource)> {
    let mut out = Vec::with_capacity(chunk.children.len() + chunk.pending.len());
    for c in &chunk.children {
        out.push((
            child_key(owner, &c.tool),
            ChildSource {
                owner: owner.to_owned(),
                source_id: source_id.to_owned(),
                tool: c.tool.clone(),
                parent_tool: c.parent_tool.clone(),
                agent: Some(c.agent.clone()),
                description: c.description.clone(),
            },
        ));
    }
    for (tool, parent_tool) in &chunk.pending {
        out.push((
            child_key(owner, tool),
            ChildSource {
                owner: owner.to_owned(),
                source_id: source_id.to_owned(),
                tool: tool.clone(),
                parent_tool: parent_tool.clone(),
                agent: None,
                description: Value::Null,
            },
        ));
    }
    out
}

fn register_children(store: &mut Store, children: Vec<(String, ChildSource)>) {
    let map = &mut store.claude_mut().children;
    for (key, source) in children {
        match map.entry(key) {
            Entry::Occupied(mut e) => {
                e.get_mut().source_id = source.source_id;
                if e.get().agent.is_none() && source.agent.is_some() {
                    e.get_mut().agent = source.agent;
                }
                if e.get().description.is_null() && !source.description.is_null() {
                    e.get_mut().description = source.description;
                }
            }
            Entry::Vacant(e) => {
                e.insert(source);
            }
        }
    }
}

pub(super) struct Snapshot {
    id: String,
    row: Option<ThreadRow>,
    transcript: Transcript,
    usage: UsageTracker,
    turn: String,
    pending: HashMap<String, String>,
    /// True for subagent threads discovered from parent tool calls whose own `.jsonl`
    /// has not been loaded yet; selecting the thread triggers a lazy read.
    lazy: bool,
    /// A follower keeps no transcript: it records what to apply to the one the UI holds.
    log: Option<Vec<Op>>,
}
/// One projected update for the UI thread to apply to an existing transcript.
pub(super) enum Op {
    Item {
        turn: String,
        id: String,
        item: Item,
        completed: bool,
        output: Option<String>,
    },
    Usage {
        message_id: String,
        counts: TokenCounts,
    },
}
impl Snapshot {
    fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            row: None,
            transcript: Default::default(),
            usage: Default::default(),
            turn: String::new(),
            pending: Default::default(),
            lazy: false,
            log: None,
        }
    }
    fn item(&mut self, id: String, item: Item, completed: bool, output: Option<String>) {
        if self.turn.is_empty() || matches!(item, Item::UserMessage { .. }) {
            self.turn.clone_from(&id);
        }
        let turn = if completed {
            self.pending
                .remove(&id)
                .unwrap_or_else(|| self.turn.clone())
        } else {
            self.pending
                .entry(id.clone())
                .or_insert_with(|| self.turn.clone())
                .clone()
        };
        if let Some(log) = &mut self.log {
            log.push(Op::Item {
                turn,
                id,
                item,
                completed,
                output,
            });
        } else {
            self.transcript
                .observe_item(turn, id, item, completed, output);
        }
    }
    fn observe_usage(&mut self, message_id: String, counts: TokenCounts) {
        if let Some(log) = &mut self.log {
            log.push(Op::Usage { message_id, counts });
        } else {
            self.usage.observe(message_id, counts);
            let window = self
                .transcript
                .usage
                .as_ref()
                .and_then(|u| u.model_context_window);
            self.transcript.usage = self.usage.to_token_usage(window);
        }
    }
}
struct Projection {
    owner: String,
    profile: Profile,
    updated: i64,
    lazy_children: bool,
    threads: HashMap<String, Snapshot>,
    /// Parent thread ID for every child discovered in this projection, so tail-only
    /// reloads retire only nested children of a reloaded child (not out-of-window siblings).
    parents: HashMap<String, String>,
    /// Children first seen while following: their rows go to the UI with the next tail.
    born: Vec<ThreadRow>,
}
impl Projection {
    fn new(owner: &str, profile: &Profile, updated: i64, lazy_children: bool) -> Self {
        let mut root = Snapshot::new(owner);
        root.transcript.loading = true;
        Self {
            owner: owner.into(),
            profile: profile.clone(),
            updated,
            lazy_children,
            threads: HashMap::from([(owner.into(), root)]),
            parents: HashMap::new(),
            born: Vec::new(),
        }
    }
    /// After the first load: keep only the turn and pending state, and record from now on.
    fn follow(self) -> Self {
        let threads = self
            .threads
            .into_iter()
            .map(|(k, s)| {
                let kept = Snapshot {
                    id: s.id,
                    row: None,
                    transcript: Default::default(),
                    usage: s.usage,
                    turn: s.turn,
                    pending: s.pending,
                    lazy: false,
                    log: Some(Vec::new()),
                };
                (k, kept)
            })
            .collect();
        Self {
            lazy_children: false,
            threads,
            ..self
        }
    }
    fn child(&mut self, id: &str, parent: &str, label: &str) {
        self.parents.insert(id.into(), parent.into());
        let recording = self.threads.values().any(|s| s.log.is_some());
        let lazy_default = self.lazy_children && !recording;
        let snapshot = self.threads.entry(id.into()).or_insert_with(|| {
            let mut s = Snapshot::new(id);
            s.lazy = lazy_default;
            s.log = recording.then(Vec::new);
            s
        });
        let r = snapshot
            .row
            .get_or_insert_with(|| row(&self.profile, id.into(), label.into(), self.updated));
        r.parent_thread_id = Some(parent.into());
        r.agent_nickname = Some(label.into());
        r.worker = true;
        if !snapshot.lazy {
            // Cold child histories are read-only. The project, session and parent journal have
            // already been verified, and Store::can_send never permits sending into a child.
            snapshot.transcript.ready = true;
            snapshot.transcript.verified = true;
        }
        if snapshot.log.is_some()
            && let Some(row) = snapshot.row.take()
        {
            self.born.push(row);
        }
    }
    fn ensure_display(&mut self, scope: &wire::Scope) -> String {
        let owner = self.owner.clone();
        let owner = owner.as_str();
        let display = scope
            .parent_tool_use_id
            .as_deref()
            .map(|tool| child_key(owner, tool))
            .unwrap_or_else(|| owner.into());
        if display != owner {
            if !self.threads.contains_key(&display) {
                self.child(&display, owner, "Claude agent");
            }
            if let Some(s) = self.threads.get_mut(&display) {
                // This child's own journal records are being projected directly.
                s.lazy = false;
                s.transcript.ready = true;
                s.transcript.verified = true;
            }
        }
        display
    }
    fn observe(&mut self, event: wire::Event) {
        match event {
            wire::Event::Item {
                scope,
                id,
                mut item,
                completed,
                output,
            } => {
                let owner = self.owner.clone();
                let display = self.ensure_display(&scope);
                super::events::rebase_agents(&owner, &display, &mut item, |child, label, _| {
                    self.child(child, &display, label)
                });
                self.threads
                    .get_mut(&display)
                    .unwrap()
                    .item(id, item, completed, output);
            }
            wire::Event::Usage {
                scope,
                message_id,
                usage,
            } => {
                let display = self.ensure_display(&scope);
                self.threads
                    .get_mut(&display)
                    .unwrap()
                    .observe_usage(message_id, usage.to_counts());
            }
            _ => {}
        }
    }
}

type Retired = (Transcript, Option<HashMap<String, String>>);
pub(super) struct Batch {
    snapshots: Arc<Mutex<Vec<Snapshot>>>,
    removed: Vec<String>,
    children: Vec<(String, ChildSource)>,
    applied: mpsc::Sender<Vec<Retired>>,
}
impl Batch {
    pub(super) fn apply(self, store: &mut Store, owner: &str) {
        let snapshots = std::mem::take(&mut *self.snapshots.lock().unwrap());
        let viewing = store.is_viewer(owner);
        let mut retired = Vec::with_capacity(snapshots.len());
        register_children(store, self.children);
        for snapshot in snapshots {
            let Snapshot {
                id,
                row,
                mut transcript,
                usage,
                pending,
                lazy,
                ..
            } = snapshot;
            if let Some(row) = row {
                store.remember_claude(row);
            }
            if lazy {
                // Keep any already-loaded child transcript intact; otherwise insert an
                // unloaded placeholder so selecting the child triggers a lazy read.
                match store.transcripts.entry(id.clone()) {
                    Entry::Occupied(_) => {}
                    Entry::Vacant(e) => {
                        transcript.loading = false;
                        transcript.ready = false;
                        transcript.verified = false;
                        e.insert(transcript);
                        store.changed.transcript(&id);
                    }
                }
                continue;
            }
            store.claude_mut().history_loads.remove(&id);
            if viewing {
                // A foreign client owns the process: the journal is all there is to read.
                transcript.loading = false;
                transcript.ready = true;
                transcript.verified = true;
            }
            let old_pending = store
                .claude_mut()
                .sessions
                .get_mut(owner)
                .unwrap()
                .events
                .pending
                .insert(id.clone(), pending);
            let prev_window = store
                .transcripts
                .get(&id)
                .and_then(|t| t.usage.as_ref())
                .and_then(|u| u.model_context_window);
            let tracker = store
                .claude_mut()
                .usage_trackers
                .entry(id.clone())
                .or_default();
            tracker.merge_newer(usage);
            if let Some(merged_usage) = tracker.to_token_usage(prev_window) {
                transcript.usage = Some(merged_usage);
            }
            if viewing && store.transcripts.get(&id).is_some_and(|t| !t.is_empty()) {
                store.changed.replace_transcript(&id);
            } else {
                store.changed.transcript(&id);
            }
            match store.transcripts.entry(id) {
                Entry::Occupied(mut e) => retired.push((e.insert(transcript), old_pending)),
                Entry::Vacant(e) => {
                    e.insert(transcript);
                }
            }
        }
        for id in self.removed {
            let p = store.claude_mut();
            p.catalog.remove(&id);
            p.children.remove(&id);
            p.history_loads.remove(&id);
            p.usage_trackers.remove(&id);
            let pending = p
                .sessions
                .get_mut(owner)
                .unwrap()
                .events
                .pending
                .remove(&id);
            store.catalog.forget_child(&id);
            store.child_threads.remove(&id);
            store.authorized_models.remove(&id);
            if let Some(transcript) = store.transcripts.remove(&id) {
                retired.push((transcript, pending));
            }
            if store.selected() == Some(&id) {
                let _ = store.open_catalog_id(owner);
            }
            store.catalog_revision += 1;
            store.changed.transcript(&id);
            store.changed.mark(Changed::THREADS);
        }
        let _ = self.applied.send(retired);
    }
}

pub(super) fn load(
    profile: &Profile,
    owner: &str,
    saved: &wire::catalog::Session,
    alive: &Weak<()>,
    emit: impl FnMut(Batch),
) -> io::Result<()> {
    let mut projection = Projection::new(owner, profile, saved.updated_at, true);
    let mut decoder = wire::Decoder::default();
    let mut cursor = wire::catalog::HistoryCursor::default();
    let eager = HashSet::new();
    let chunk = saved.history_tail_from(&mut cursor, &eager, false, |record| {
        if alive.strong_count() == 0 {
            return Err(io::Error::other("Claude history was closed"));
        }
        for e in decoder.decode_value(record)? {
            projection.observe(e);
        }
        Ok(())
    })?;
    if let Some(root) = projection.threads.get_mut(owner) {
        root.transcript.cursor = encode_cursor(&saved.id, chunk.start);
    }
    let children = child_sources(owner, &saved.id, &chunk);
    publish(
        projection.threads.into_values(),
        std::iter::empty(),
        children,
        alive,
        emit,
    )
}

/// An older byte-range chunk decoded on a background reader to prepend to an open
/// parent or child transcript.
pub(super) struct OlderPage {
    id: String,
    items: Vec<(crate::transcript::ItemKey, Item, Option<String>)>,
    usage: UsageTracker,
    cursor: Option<String>,
    child_rows: Vec<ThreadRow>,
    children: Vec<(String, ChildSource)>,
}

impl OlderPage {
    pub(super) fn apply(self, store: &mut Store) {
        let had_children = !self.child_rows.is_empty();
        for row in self.child_rows {
            let child_id = row.id.clone();
            if !store.claude().catalog.contains_key(&child_id) {
                store.remember_claude(row);
            }
            store.transcripts.entry(child_id).or_default();
        }
        register_children(store, self.children);
        let merged_usage = {
            let window = store
                .transcripts
                .get(&self.id)
                .and_then(|t| t.usage.as_ref())
                .and_then(|u| u.model_context_window);
            let tracker = store
                .claude_mut()
                .usage_trackers
                .entry(self.id.clone())
                .or_default();
            tracker.merge_older(self.usage);
            tracker.to_token_usage(window)
        };
        let t = store.transcripts.entry(self.id.clone()).or_default();
        t.prepend_history_page(self.items);
        if let Some(usage) = merged_usage {
            t.usage = Some(usage);
        }
        t.cursor = self.cursor;
        t.loading = false;
        t.error = None;
        store.changed.transcript(&self.id);
        if had_children {
            store.changed.mark(Changed::THREADS);
        }
    }
}

pub(super) fn load_older(
    profile: &Profile,
    owner: &str,
    saved: &wire::catalog::Session,
    child: Option<&ChildSource>,
    older_offset: u64,
) -> io::Result<OlderPage> {
    let mut projection = Projection::new(owner, profile, saved.updated_at, true);
    let mut decoder = wire::Decoder::default();
    let (target_id, chunk) = match child {
        None => {
            let chunk = saved.history_older(older_offset, |record| {
                for e in decoder.decode_value(record)? {
                    projection.observe(e);
                }
                Ok(())
            })?;
            (owner.to_owned(), chunk)
        }
        Some(source) => {
            let target = child_key(owner, &source.tool);
            let chunk = match source.agent.as_deref() {
                Some(agent) => {
                    saved.child_history_older(&source.tool, agent, older_offset, |record| {
                        for e in decoder.decode_value(record)? {
                            projection.observe(e);
                        }
                        Ok(())
                    })?
                }
                None => wire::catalog::Chunk {
                    start: 0,
                    children: Vec::new(),
                    pending: Vec::new(),
                },
            };
            (target, chunk)
        }
    };
    let (items, usage) = projection
        .threads
        .remove(&target_id)
        .map(|s| (s.transcript.into_ordered_items(), s.usage))
        .unwrap_or_default();
    let child_rows: Vec<ThreadRow> = projection
        .threads
        .into_iter()
        .filter(|(id, _)| id != owner && id != &target_id)
        .filter_map(|(_, s)| s.row)
        .collect();
    let children = child_sources(owner, &saved.id, &chunk);
    Ok(OlderPage {
        id: target_id,
        items,
        usage,
        cursor: encode_cursor(&saved.id, chunk.start),
        child_rows,
        children,
    })
}

/// Complete state needed to attach a lazily opened subagent to an active live viewer
/// without losing in-flight `tool_use` or multi-block `message.id` decoder state.
pub(super) struct AttachedChild {
    watched: wire::catalog::WatchedChild,
    id: String,
    parent: String,
    turn: String,
    pending: HashMap<String, String>,
    scope: wire::Scope,
    decoder: wire::Decoder,
}

/// Result of lazily opening one subagent `.jsonl` (tail-first).
pub(super) struct ChildLoaded {
    owner: String,
    id: String,
    tool: String,
    parent_tool: Option<String>,
    found: bool,
    agent: Option<String>,
    transcript: Transcript,
    usage: UsageTracker,
    turn: String,
    pending: HashMap<String, String>,
    scope: wire::Scope,
    decoder: wire::Decoder,
    watched: Option<wire::catalog::WatchedChild>,
    child_rows: Vec<ThreadRow>,
    children: Vec<(String, ChildSource)>,
}

impl ChildLoaded {
    pub(super) fn apply(self, store: &mut Store) {
        // A live follower tick may have discovered this child's sidecar and streamed newer
        // records while the lazy read was in flight. Do not roll back the live transcript
        // or clobber the follower's decoder/projection with an older snapshot.
        if store.transcripts.get(&self.id).is_some_and(|t| t.ready) {
            return;
        }
        if let Some(agent) = self.agent
            && let Some(source) = store.claude_mut().children.get_mut(&self.id)
        {
            source.agent = Some(agent);
        }
        let had_children = !self.child_rows.is_empty();
        for row in self.child_rows {
            let child_id = row.id.clone();
            if !store.claude().catalog.contains_key(&child_id) {
                store.remember_claude(row);
            }
            store.transcripts.entry(child_id).or_default();
        }
        register_children(store, self.children);
        let live_viewer = store.is_viewer(&self.owner);
        if !self.found && live_viewer {
            // The subagent has not written its sidecar yet while the parent is live: keep
            // it watchable so `Follower::advance` discovers it as soon as `.meta.json` lands,
            // and do not freeze an empty transcript as `ready`.
            if let Some(viewer) = store
                .claude_mut()
                .sessions
                .get_mut(&self.owner)
                .and_then(|s| s.viewer.as_mut())
            {
                viewer.watch_pending(self.tool, self.parent_tool);
            }
            let t = store.transcripts.entry(self.id.clone()).or_default();
            t.loading = false;
            t.error = None;
            store.changed.transcript(&self.id);
            return;
        }
        if let Some(session) = store.claude_mut().sessions.get_mut(&self.owner) {
            session
                .events
                .pending
                .insert(self.id.clone(), self.pending.clone());
            if let Some(viewer) = session.viewer.as_mut()
                && let Some(watched) = self.watched
            {
                let parent = self
                    .parent_tool
                    .as_deref()
                    .map(|p| child_key(&self.owner, p))
                    .unwrap_or_else(|| self.owner.clone());
                viewer.watch_child(AttachedChild {
                    watched,
                    id: self.id.clone(),
                    parent,
                    turn: self.turn,
                    pending: self.pending,
                    scope: self.scope,
                    decoder: self.decoder,
                });
            }
        }
        let mut transcript = self.transcript;
        let tracker = store
            .claude_mut()
            .usage_trackers
            .entry(self.id.clone())
            .or_default();
        tracker.merge_newer(self.usage);
        if let Some(usage) = tracker.to_token_usage(None) {
            transcript.usage = Some(usage);
        }
        transcript.loading = false;
        transcript.ready = true;
        transcript.verified = true;
        transcript.error = None;
        store.transcripts.insert(self.id.clone(), transcript);
        store.changed.transcript(&self.id);
        if had_children {
            store.changed.mark(Changed::THREADS);
        }
    }
}

pub(super) fn load_child(
    profile: &Profile,
    owner: &str,
    saved: &wire::catalog::Session,
    source: &ChildSource,
) -> io::Result<ChildLoaded> {
    let target_id = child_key(owner, &source.tool);
    let mut projection = Projection::new(owner, profile, saved.updated_at, true);
    let mut decoder = wire::Decoder::default();
    let tail = saved.child_history_tail(
        &source.tool,
        source.parent_tool.as_deref(),
        source.agent.as_deref(),
        &source.description,
        |record| {
            for e in decoder.decode_value(record)? {
                projection.observe(e);
            }
            Ok(())
        },
    )?;
    let found = tail.is_some();
    let (agent, watched, cursor, children) = match tail {
        Some(tail) => (
            Some(tail.agent),
            Some(tail.watched),
            encode_cursor(&saved.id, tail.chunk.start),
            child_sources(owner, &saved.id, &tail.chunk),
        ),
        None => (None, None, None, Vec::new()),
    };
    let mut snapshot = projection
        .threads
        .remove(&target_id)
        .unwrap_or_else(|| Snapshot::new(&target_id));
    snapshot.transcript.cursor = cursor;
    let child_rows: Vec<ThreadRow> = projection
        .threads
        .into_iter()
        .filter(|(id, _)| id != owner && id != &target_id)
        .filter_map(|(_, s)| s.row)
        .collect();
    Ok(ChildLoaded {
        owner: owner.to_owned(),
        id: target_id,
        tool: source.tool.clone(),
        parent_tool: source.parent_tool.clone(),
        found,
        agent,
        transcript: snapshot.transcript,
        usage: snapshot.usage,
        turn: snapshot.turn,
        pending: snapshot.pending,
        scope: wire::Scope {
            session_id: saved.id.clone(),
            parent_tool_use_id: Some(source.tool.clone()),
        },
        decoder,
        watched,
        child_rows,
        children,
    })
}

/// What a read-only viewer keeps between ticks so only appended journal bytes are parsed:
/// the decoder and projection state, and where the last complete line ended.
pub(super) struct Follower {
    saved: wire::catalog::Session,
    decoder: wire::Decoder,
    projection: Projection,
    cursor: wire::catalog::HistoryCursor,
}
/// The items one tick appended, for the UI thread to apply in place.
pub(super) struct Tail {
    ops: Vec<(String, Vec<Op>)>,
    born: Vec<ThreadRow>,
}
impl Tail {
    pub(super) fn apply(self, store: &mut Store) {
        for row in self.born {
            let key = row.id.clone();
            store.remember_claude(row);
            let t = store.transcripts.entry(key.clone()).or_default();
            let was_unloaded = !t.ready;
            t.loading = false;
            t.ready = true;
            t.verified = true;
            if was_unloaded {
                store.claude_mut().history_loads.remove(&key);
            }
        }
        for (key, ops) in self.ops {
            let mut usage_updates = Vec::new();
            let (was_unloaded, window) = {
                let t = store.transcripts.entry(key.clone()).or_default();
                let was_unloaded = !t.ready;
                t.loading = false;
                t.ready = true;
                t.verified = true;
                for op in ops {
                    match op {
                        Op::Item {
                            turn,
                            id,
                            item,
                            completed,
                            output,
                        } => t.observe_item(turn, id, item, completed, output),
                        Op::Usage { message_id, counts } => {
                            usage_updates.push((message_id, counts));
                        }
                    }
                }
                let window = t.usage.as_ref().and_then(|u| u.model_context_window);
                (was_unloaded, window)
            };
            if !usage_updates.is_empty() {
                let tracker = store
                    .claude_mut()
                    .usage_trackers
                    .entry(key.clone())
                    .or_default();
                for (message_id, counts) in usage_updates {
                    tracker.observe(message_id, counts);
                }
                let updated = tracker.to_token_usage(window);
                store.transcripts.entry(key.clone()).or_default().usage = updated;
            }
            if was_unloaded {
                store.claude_mut().history_loads.remove(&key);
            }
            store.changed.transcript(&key);
        }
    }
}
impl Follower {
    pub(super) fn last_child_write(&self) -> Option<std::time::SystemTime> {
        self.cursor.last_child_write()
    }
    pub(super) fn watches_children(&self) -> bool {
        self.cursor.watches_children()
    }
    pub(super) fn attach_child(&mut self, mut child: AttachedChild) {
        if !self.cursor.attach_child(child.watched) {
            return;
        }
        self.decoder.adopt_scope(&mut child.decoder, &child.scope);
        self.projection
            .parents
            .insert(child.id.clone(), child.parent);
        self.projection.threads.insert(
            child.id.clone(),
            Snapshot {
                id: child.id,
                row: None,
                transcript: Default::default(),
                usage: Default::default(),
                turn: child.turn,
                pending: child.pending,
                lazy: false,
                log: Some(Vec::new()),
            },
        );
    }
    pub(super) fn watch_pending(&mut self, tool: String, parent_tool: Option<String>) {
        self.cursor.watch_pending(tool, parent_tool);
    }

    /// Read the journal tail window, publish it, and keep what following needs.
    pub(super) fn load(
        profile: &Profile,
        owner: &str,
        saved: wire::catalog::Session,
        previous: Option<&mut Follower>,
        watch_active: bool,
        alive: &Weak<()>,
        emit: impl FnMut(Batch),
    ) -> io::Result<Self> {
        let eager = previous
            .as_ref()
            .map(|f| f.cursor.watched_children())
            .unwrap_or_default();
        let mut projection = Projection::new(owner, profile, saved.updated_at, true);
        let mut decoder = wire::Decoder::default();
        let mut cursor = wire::catalog::HistoryCursor::default();
        let mut consume = |record| {
            if alive.strong_count() == 0 {
                return Err(io::Error::other("Claude history was closed"));
            }
            for e in decoder.decode_value(record)? {
                projection.observe(e);
            }
            Ok(())
        };
        let chunk = saved.history_tail_from(&mut cursor, &eager, watch_active, &mut consume)?;
        if let Some(prev) = previous.as_ref()
            && let Some(tool) = prev.cursor.invalidated_child()
            && chunk.start > 0
            && !cursor.watched_children().contains(tool)
            && !prev
                .projection
                .parents
                .get(&child_key(owner, tool))
                .is_some_and(|parent| {
                    cursor
                        .positioned_children()
                        .any(|t| child_key(owner, t) == *parent)
                })
        {
            saved.reload_child(&mut cursor, &prev.cursor, tool, &mut consume)?;
            let id = child_key(owner, tool);
            if let Some(parent) = prev.projection.parents.get(&id)
                && let Some(s) = projection.threads.get_mut(&id)
            {
                // No parent link was replayed for this child. Keep its existing row.
                s.row = None;
                projection.parents.insert(id, parent.clone());
            }
        }
        if let Some(root) = projection.threads.get_mut(owner) {
            root.transcript.cursor = encode_cursor(&saved.id, chunk.start);
        }
        let children = child_sources(owner, &saved.id, &chunk);
        // The snapshots are consumed by the UI; a follower keeps copies of their state.
        let kept: Vec<(String, String, HashMap<String, String>)> = projection
            .threads
            .values()
            .map(|s| (s.id.clone(), s.turn.clone(), s.pending.clone()))
            .collect();
        let mut parents = std::mem::take(&mut projection.parents);
        // A replacement can drop an entire nested tool call. When the full parent was
        // re-read (`chunk.start == 0`), retire any child that vanished. When only the tail
        // window was re-read (`chunk.start > 0`), retire only nested children whose
        // enclosing child was eagerly reloaded (never top-level children whose Agent call
        // simply fell before the new tail window).
        let reloaded_children: HashSet<String> = cursor
            .positioned_children()
            .map(|tool| child_key(owner, tool))
            .collect();
        let mut removed = HashSet::new();
        let mut retained = HashMap::new();
        let mut born = Vec::new();
        if let Some(prev) = previous {
            for id in prev.projection.threads.keys() {
                if projection.threads.contains_key(id) {
                    continue;
                }
                if chunk.start == 0
                    || prev
                        .projection
                        .parents
                        .get(id)
                        .is_some_and(|parent| reloaded_children.contains(parent))
                {
                    removed.insert(id.clone());
                }
            }
            // Retire descendants of vanished links as well, without relying on map order.
            loop {
                let before = removed.len();
                for (id, parent) in &prev.projection.parents {
                    if removed.contains(parent) && !projection.threads.contains_key(id) {
                        removed.insert(id.clone());
                    }
                }
                if removed.len() == before {
                    break;
                }
            }
            for (id, s) in prev.projection.threads.drain() {
                if removed.contains(&id) || projection.threads.contains_key(&id) {
                    continue;
                }
                if let Some(parent) = prev.projection.parents.remove(&id) {
                    parents.insert(id.clone(), parent);
                }
                retained.insert(id, s);
            }
            for tool in eager {
                let id = child_key(owner, &tool);
                // Pending links may not have produced a projection yet.
                if retained.contains_key(&id)
                    || (chunk.start > 0
                        && !removed.contains(&id)
                        && !projection.threads.contains_key(&id))
                {
                    cursor.retain_child(&prev.cursor, &tool);
                    decoder.adopt_scope(
                        &mut prev.decoder,
                        &wire::Scope {
                            session_id: saved.id.clone(),
                            parent_tool_use_id: Some(tool),
                        },
                    );
                }
            }
            born.extend(
                prev.projection
                    .born
                    .drain(..)
                    .filter(|row| retained.contains_key(&row.id)),
            );
        }
        publish(
            projection.threads.into_values(),
            removed.into_iter(),
            children,
            alive,
            emit,
        )?;
        let mut follow = Projection::new(owner, profile, saved.updated_at, false);
        follow.parents = parents;
        follow.threads = kept
            .into_iter()
            .map(|(id, turn, pending)| {
                let mut s = Snapshot::new(&id);
                s.turn = turn;
                s.pending = pending;
                (id, s)
            })
            .collect();
        let mut projection = follow.follow();
        projection.threads.extend(retained);
        projection.born = born;
        Ok(Self {
            saved,
            decoder,
            projection,
            cursor,
        })
    }

    /// Parse what was appended since the last read. `false` when the journal was truncated
    /// or replaced: the caller reads it again from the start.
    pub(super) fn advance(&mut self, alive: &Weak<()>, emit: impl FnMut(Tail)) -> io::Result<bool> {
        let Self {
            saved,
            decoder,
            projection,
            cursor,
        } = self;
        let current = saved.history_from(cursor, |record| {
            if alive.strong_count() == 0 {
                return Err(io::Error::other("Claude history was closed"));
            }
            for e in decoder.decode_value(record)? {
                projection.observe(e);
            }
            Ok(())
        })?;
        if !current {
            return Ok(false);
        }
        self.publish_tail(emit);
        Ok(true)
    }

    pub(super) fn publish_tail(&mut self, mut emit: impl FnMut(Tail)) {
        let ops: Vec<_> = self
            .projection
            .threads
            .values_mut()
            .filter_map(|s| {
                let log = s.log.as_mut().map(std::mem::take)?;
                (!log.is_empty()).then(|| (s.id.clone(), log))
            })
            .collect();
        let born = std::mem::take(&mut self.projection.born);
        if !ops.is_empty() || !born.is_empty() {
            emit(Tail { ops, born });
        }
    }
}
fn publish(
    mut snapshots: impl Iterator<Item = Snapshot>,
    mut removed: impl Iterator<Item = String>,
    children: Vec<(String, ChildSource)>,
    alive: &Weak<()>,
    mut emit: impl FnMut(Batch),
) -> io::Result<()> {
    let mut children = Some(children);
    loop {
        let contents: Vec<_> = snapshots.by_ref().take(THREADS_PER_BATCH).collect();
        let removed: Vec<_> = removed
            .by_ref()
            .take(THREADS_PER_BATCH - contents.len())
            .collect();
        if contents.is_empty() && removed.is_empty() {
            return Ok(());
        }
        let contents = Arc::new(Mutex::new(contents));
        let (tx, rx) = mpsc::channel();
        emit(Batch {
            snapshots: contents.clone(),
            removed,
            children: children.take().unwrap_or_default(),
            applied: tx,
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(_retired) => break,
                Err(mpsc::RecvTimeoutError::Timeout) if alive.strong_count() > 0 => continue,
                _ => {
                    // The mailbox may outlive its window. Reclaim the unapplied page here.
                    contents.lock().unwrap().clear();
                    return Err(io::Error::other("Claude history was closed"));
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn fixture(profile: &Profile, owner: &str, events: Vec<wire::Event>) -> Batch {
    let mut projection = Projection::new(owner, profile, 0, false);
    for event in events {
        projection.observe(event);
    }
    let (applied, _) = mpsc::channel();
    Batch {
        snapshots: Arc::new(Mutex::new(projection.threads.into_values().collect())),
        applied,
        removed: Vec::new(),
        children: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_page_waits_for_the_ui_and_dropped_windows_reclaim_unswapped_history() {
        let token = Arc::new(());
        let alive = Arc::downgrade(&token);
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let snapshots = (0..(THREADS_PER_BATCH * 3)).map(|i| Snapshot::new(&i.to_string()));
            publish(snapshots, std::iter::empty(), Vec::new(), &alive, |batch| {
                tx.send(batch).unwrap()
            })
        });
        let first = rx.recv().unwrap();
        assert_eq!(first.snapshots.lock().unwrap().len(), THREADS_PER_BATCH);
        assert!(rx.try_recv().is_err());
        first.applied.send(Vec::new()).unwrap();
        let orphan = rx.recv().unwrap();
        assert_eq!(orphan.snapshots.lock().unwrap().len(), THREADS_PER_BATCH);
        drop(token);
        assert!(reader.join().unwrap().is_err());
        assert!(orphan.snapshots.lock().unwrap().is_empty());
    }

    #[test]
    fn history_projection_applies_usage_across_initial_load_older_pages_and_tail_follow() {
        let profile = Profile {
            project: PathBuf::from("/fixture"),
            route: Runtime::Claude.route(None),
            provider: SUBSCRIPTION_PROVIDER.into(),
        };
        let owner = session_key(
            &profile.route.billing,
            "11111111-1111-4111-8111-111111111111",
        );
        let launcher = Launcher {
            ox: PathBuf::new(),
            path: Default::default(),
            profiles: Profiles {
                subscription: PathBuf::new(),
                api: PathBuf::new(),
            },
            index: PathBuf::new(),
            aliases: vec![],
            alias_efforts: HashMap::new(),
            stock_clients: None,
        };
        let project = Project {
            launcher: Arc::new(launcher),
            deliver: Arc::new(|_| {}),
            sessions: HashMap::from([(
                owner.clone(),
                Process {
                    generation: 1,
                    initialized: true,
                    ..Default::default()
                },
            )]),
            catalog: Default::default(),
            asks: Default::default(),
            dispatching_worker: None,
            worker: None,
            worker_blank: None,
            worker_model: None,
            serial: 1,
            native: Default::default(),
            failed_before_send: Default::default(),
            children: Default::default(),
            history_loads: Default::default(),
            resume_efforts: Default::default(),
            usage_trackers: Default::default(),
        };
        let mut store = Store::with_link(profile.clone(), links::Link::Claude(Box::new(project)));
        let scope = wire::Scope {
            session_id: "11111111-1111-4111-8111-111111111111".into(),
            parent_tool_use_id: None,
        };
        let usage_event = |message_id: &str, input: u64, output: u64| wire::Event::Usage {
            scope: scope.clone(),
            message_id: message_id.into(),
            usage: wire::MessageUsage {
                input_tokens: input,
                output_tokens: output,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            },
        };

        // 1. Initial history load projects deduplicated usage into transcript.
        let batch = fixture(
            &profile,
            &owner,
            vec![
                usage_event("msg-2", 2000, 100),
                usage_event("msg-2", 2000, 250),
            ],
        );
        batch.apply(&mut store, &owner);
        let u1 = store
            .transcript(&owner)
            .and_then(|t| t.usage.as_ref())
            .expect("initial history usage");
        assert_eq!(u1.total.total_tokens, 2250);
        assert_eq!(u1.last.total_tokens, 2250);

        // 2. Older page merges earlier msg-1 into total without overwriting `last`.
        let mut older_tracker = UsageTracker::default();
        older_tracker.observe(
            "msg-1".into(),
            wire::MessageUsage {
                input_tokens: 1000,
                output_tokens: 150,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            }
            .to_counts(),
        );
        older_tracker.observe(
            "msg-2".into(),
            wire::MessageUsage {
                input_tokens: 2000,
                output_tokens: 250,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
            }
            .to_counts(),
        );
        OlderPage {
            id: owner.clone(),
            items: Vec::new(),
            usage: older_tracker,
            cursor: None,
            child_rows: Vec::new(),
            children: Vec::new(),
        }
        .apply(&mut store);
        let u2 = store.transcript(&owner).unwrap().usage.as_ref().unwrap();
        assert_eq!(u2.total.total_tokens, 3400);
        assert_eq!(u2.last.total_tokens, 2250);

        // 3. Follower Tail applies live Op::Usage onto the existing tracker.
        Tail {
            ops: vec![(
                owner.clone(),
                vec![Op::Usage {
                    message_id: "msg-3".into(),
                    counts: wire::MessageUsage {
                        input_tokens: 3000,
                        output_tokens: 300,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: 0,
                    }
                    .to_counts(),
                }],
            )],
            born: Vec::new(),
        }
        .apply(&mut store);
        let u3 = store.transcript(&owner).unwrap().usage.as_ref().unwrap();
        assert_eq!(u3.total.total_tokens, 6700);
        assert_eq!(u3.last.total_tokens, 3300);
    }

    #[test]
    fn usage_tracker_incremental_totals_match_overwrite_and_merges() {
        let counts = |input: i64, output: i64, cached: i64| TokenCounts {
            total_tokens: input + output + cached,
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: cached,
            reasoning_output_tokens: 0,
        };
        let mut tracker = UsageTracker::default();
        tracker.observe("m1".into(), counts(100, 20, 10));
        // Overwrite m1 with higher output tokens.
        tracker.observe("m1".into(), counts(100, 50, 10));
        tracker.observe("m2".into(), counts(200, 30, 0));

        let mut older = UsageTracker::default();
        older.observe("m0".into(), counts(50, 10, 5));
        // Duplicate m1 in older must not overwrite newer m1 or double-count.
        older.observe("m1".into(), counts(999, 999, 999));
        tracker.merge_older(older);

        let mut newer = UsageTracker::default();
        newer.observe("m2".into(), counts(200, 80, 0));
        newer.observe("m3".into(), counts(300, 40, 20));
        tracker.merge_newer(newer);

        let usage = tracker.to_token_usage(Some(200_000)).expect("usage");
        // m0 (65) + m1 (160) + m2 (280) + m3 (360) = 865
        assert_eq!(usage.total.total_tokens, 865);
        assert_eq!(usage.total.input_tokens, 650);
        assert_eq!(usage.total.output_tokens, 180);
        assert_eq!(usage.total.cached_input_tokens, 35);
        assert_eq!(usage.last.total_tokens, 360);

        // Follower mode logs Op::Usage without growing Snapshot.usage.by_message.
        let mut follower = Snapshot::new("s");
        follower.log = Some(Vec::new());
        follower.observe_usage("m4".into(), counts(10, 5, 0));
        assert!(follower.usage.by_message.is_empty());
        assert_eq!(follower.log.as_ref().unwrap().len(), 1);
    }
}
