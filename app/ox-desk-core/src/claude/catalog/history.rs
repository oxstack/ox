//! Read the parent journal and the sidechains linked by its tool calls. A live viewer
//! keeps the link graph and one complete-line cursor per journal between refreshes.
use super::*;
use std::{collections::HashSet, os::unix::fs::MetadataExt, time::SystemTime};

pub(crate) const TAIL_BYTES: u64 = 512 * 1024;
const SCAN_BUF: usize = 8 * 1024;
/// Upper bound on how far a single tail or older page steps backward to align on a
/// user turn boundary or close an unmatched `tool_result`. Beyond this cap the page
/// stops and `Transcript::prepend_history_page` reconciles any split tool pair.
const MAX_TOOL_PAIR_BACKSCAN: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    modified: Option<SystemTime>,
}

impl From<&fs::Metadata> for Stamp {
    fn from(meta: &fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            length: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

#[derive(Clone, Copy)]
struct Position {
    stamp: Stamp,
    offset: u64,
}

#[derive(Clone)]
struct Child {
    agent: String,
    tool: String,
    parent_tool: Option<String>,
    description: Value,
    position: Option<Position>,
}

/// Lightweight metadata for a subagent link discovered in a parent (or enclosing child)
/// chunk without eagerly opening `subagents/agent-<id>.jsonl`.
#[derive(Clone, Debug)]
pub(crate) struct ChildRef {
    pub(crate) agent: String,
    pub(crate) tool: String,
    pub(crate) parent_tool: Option<String>,
    pub(crate) description: Value,
    /// True when the observed `toolUseResult` reported `status == "async_launched"`.
    pub(crate) active: bool,
}

/// Metadata returned from reading one tail or older byte-range chunk.
pub(crate) struct Chunk {
    /// Byte offset where this chunk began (`0` means byte 0 of the journal was reached).
    pub(crate) start: u64,
    /// Subagents whose `toolUseResult.agentId` appeared in this chunk.
    pub(crate) children: Vec<ChildRef>,
    /// `Agent`/`Task` tool call IDs seen without a matching `toolUseResult.agentId` yet.
    pub(crate) pending: Vec<(String, Option<String>)>,
}

/// A lazily opened child journal positioned at its tail EOF so an active live viewer can
/// continue following appends without re-reading it.
pub(crate) struct WatchedChild {
    agent: String,
    tool: String,
    parent_tool: Option<String>,
    description: Value,
    position: Position,
}

/// Result of lazily reading the tail chunk of one subagent journal.
pub(crate) struct ChildTail {
    pub(crate) agent: String,
    pub(crate) chunk: Chunk,
    pub(crate) watched: WatchedChild,
}

#[derive(Default)]
struct Links {
    children: Vec<Child>,
    agents: HashSet<String>,
    /// Tool use ID -> enclosing agent tool use ID, while waiting for a sidecar or result.
    pending: HashMap<String, Option<String>>,
    sidecars: sidecars::Sidecars,
}

impl Links {
    fn child(
        &mut self,
        agent: String,
        tool: String,
        parent_tool: Option<String>,
        description: Value,
    ) {
        self.pending.remove(&tool);
        if self.agents.insert(agent.clone()) {
            self.children.push(Child {
                agent,
                tool,
                parent_tool,
                description,
                position: None,
            });
        }
    }
}

#[derive(Default)]
pub(crate) struct HistoryCursor {
    root: Option<Position>,
    links: Links,
    /// Running (`async_launched`) subagents seen in a live viewer's tail whose mtime is
    /// checked via `stat` for liveness without eagerly reading their `.jsonl`.
    monitored_agents: HashSet<String>,
    monitored_write: Option<SystemTime>,
    invalidated_child: Option<String>,
}

impl HistoryCursor {
    pub(crate) fn last_child_write(&self) -> Option<SystemTime> {
        self.links
            .children
            .iter()
            .filter_map(|c| c.position?.stamp.modified)
            .chain(self.monitored_write)
            .max()
    }

    pub(crate) fn watches_children(&self) -> bool {
        !self.links.children.is_empty()
            || !self.links.pending.is_empty()
            || !self.monitored_agents.is_empty()
    }

    /// Tool use IDs currently followed by this cursor, preserved across reloads when a
    /// journal is replaced on disk.
    pub(crate) fn watched_children(&self) -> HashSet<String> {
        self.links
            .children
            .iter()
            .map(|c| c.tool.clone())
            .chain(self.links.pending.keys().cloned())
            .collect()
    }

    pub(crate) fn positioned_children(&self) -> impl Iterator<Item = &str> {
        self.links
            .children
            .iter()
            .filter_map(|child| child.position.as_ref().map(|_| child.tool.as_str()))
    }

    pub(crate) fn invalidated_child(&self) -> Option<&str> {
        self.invalidated_child.as_deref()
    }

    /// Restore a watch whose link lay outside the reloaded window.
    pub(crate) fn retain_child(&mut self, previous: &Self, tool: &str) {
        if let Some(child) = previous.links.children.iter().find(|c| c.tool == tool)
            && self.links.agents.insert(child.agent.clone())
        {
            self.links.pending.remove(tool);
            self.monitored_agents.remove(&child.agent);
            self.links.children.push(child.clone());
        } else if let Some(parent) = previous.links.pending.get(tool) {
            self.watch_pending(tool.to_owned(), parent.clone());
        }
    }

    /// Start following a lazily opened subagent from the tail EOF position it already read.
    /// Returns `false` if the follower is already tracking this child.
    pub(crate) fn attach_child(&mut self, child: WatchedChild) -> bool {
        self.links.pending.remove(&child.tool);
        self.monitored_agents.remove(&child.agent);
        if self.links.children.iter().any(|c| c.tool == child.tool) {
            return false;
        }
        if self.links.agents.insert(child.agent.clone()) {
            self.links.children.push(Child {
                agent: child.agent,
                tool: child.tool,
                parent_tool: child.parent_tool,
                description: child.description,
                position: Some(child.position),
            });
            true
        } else {
            false
        }
    }

    /// Register a pending `Agent`/`Task` tool call (no `.meta.json` sidecar on disk yet)
    /// so subsequent live-viewer ticks discover and stream it once its sidecar appears.
    pub(crate) fn watch_pending(&mut self, tool: String, parent_tool: Option<String>) {
        if !self.links.children.iter().any(|c| c.tool == tool) {
            self.links.pending.entry(tool).or_insert(parent_tool);
        }
    }
}

impl Session {
    pub fn history(&self, consume: impl FnMut(Value) -> io::Result<()>) -> io::Result<()> {
        self.history_from(&mut HistoryCursor::default(), consume)
            .map(drop)
    }

    /// Returns false when any already-read file disappeared, shrank, or was replaced.
    /// Discard the in-progress projection in that case and reload from the beginning.
    pub(crate) fn history_from(
        &self,
        cursor: &mut HistoryCursor,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<bool> {
        self.check_origin()?;
        let mut replay = Replay {
            session: self,
            links: &mut cursor.links,
            consume: &mut consume,
        };
        if !replay.read(&self.path, None, &mut cursor.root)? {
            return Ok(false);
        }
        cursor.invalidated_child = replay.read_children()?;
        if cursor.invalidated_child.is_some() {
            return Ok(false);
        }
        self.refresh_monitored_writes(cursor)?;
        Ok(true)
    }

    /// An invalidated out-of-window child still has a known link, but its old position
    /// cannot be reused. Replay it before restoring the other out-of-window watches.
    pub(crate) fn reload_child(
        &self,
        cursor: &mut HistoryCursor,
        previous: &HistoryCursor,
        tool: &str,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(child) = previous.links.children.iter().find(|c| c.tool == tool) else {
            return Ok(());
        };
        cursor.links.child(
            child.agent.clone(),
            child.tool.clone(),
            child.parent_tool.clone(),
            child.description.clone(),
        );
        let mut replay = Replay {
            session: self,
            links: &mut cursor.links,
            consume: &mut consume,
        };
        let _ = replay.read_children()?;
        Ok(())
    }

    /// Stat-only liveness check for active background subagents in a live viewer that
    /// have not been opened yet (zero file opens, zero JSON parsing).
    fn refresh_monitored_writes(&self, cursor: &mut HistoryCursor) -> io::Result<()> {
        if cursor.monitored_agents.is_empty() {
            cursor.monitored_write = None;
            return Ok(());
        }
        let session_dir = self.path.with_extension("");
        let directory = session_dir.join("subagents");
        if !directory_is_plain(&session_dir)? || !directory_is_plain(&directory)? {
            cursor.monitored_write = None;
            return Ok(());
        }
        cursor.monitored_write = cursor
            .monitored_agents
            .iter()
            .filter(|agent| sidecars::valid_agent_id(agent))
            .filter_map(|agent| {
                let meta =
                    fs::symlink_metadata(directory.join(format!("agent-{agent}.jsonl"))).ok()?;
                meta.is_file().then(|| meta.modified().ok()).flatten()
            })
            .max();
        Ok(())
    }

    /// Read the tail window (at least `TAIL_BYTES`, stepping backward if needed for visible
    /// items or complete tool pairs) of the parent journal, positioning `cursor` at the
    /// tail EOF for live following. Subagents are NOT eagerly read unless their tool ID
    /// appears in `eager_children` (used when reloading a live viewer that was already
    /// watching those children). When `watch_active` is true (live viewer), still-pending
    /// and `async_launched` subagents are registered for stat-only sidecar/mtime checks
    /// without eagerly reading their journals.
    pub(crate) fn history_tail_from(
        &self,
        cursor: &mut HistoryCursor,
        eager_children: &HashSet<String>,
        watch_active: bool,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<Chunk> {
        self.check_origin()?;
        let (mut file, stamp) = open_root(&self.path)?;
        let (start, tail_eof, rows) = if stamp.length <= TAIL_BYTES {
            let (rows, offset) = read_raw_range(&mut file, self, None, 0, stamp.length, true)?;
            (0, offset, rows.into_iter().map(|(_, r)| r).collect())
        } else {
            confirm_project(&mut file, self, stamp.length)?;
            read_backward_chunk(&mut file, self, None, stamp.length, TAIL_BYTES)?
        };
        cursor.root = Some(Position {
            stamp,
            offset: tail_eof,
        });

        let mut chunk = collect_and_emit(rows, None, &mut consume)?;
        chunk.start = start;

        if !eager_children.is_empty() {
            for child in &chunk.children {
                if eager_children.contains(&child.tool) {
                    cursor.links.child(
                        child.agent.clone(),
                        child.tool.clone(),
                        child.parent_tool.clone(),
                        child.description.clone(),
                    );
                }
            }
            for (tool, parent_tool) in &chunk.pending {
                if eager_children.contains(tool) {
                    cursor
                        .links
                        .pending
                        .insert(tool.clone(), parent_tool.clone());
                }
            }
            let mut replay = Replay {
                session: self,
                links: &mut cursor.links,
                consume: &mut consume,
            };
            let _ = replay.read_children()?;
        }

        if watch_active {
            for (tool, parent_tool) in &chunk.pending {
                cursor.watch_pending(tool.clone(), parent_tool.clone());
            }
            for child in &chunk.children {
                if child.active && !cursor.links.agents.contains(&child.agent) {
                    cursor.monitored_agents.insert(child.agent.clone());
                }
            }
            self.refresh_monitored_writes(cursor)?;
        }

        Ok(chunk)
    }

    /// Read the previous chunk strictly before `older_offset` from the parent journal.
    pub(crate) fn history_older(
        &self,
        older_offset: u64,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<Chunk> {
        self.check_origin()?;
        if older_offset == 0 {
            return Ok(Chunk {
                start: 0,
                children: Vec::new(),
                pending: Vec::new(),
            });
        }
        let (mut file, stamp) = open_root(&self.path)?;
        if older_offset > stamp.length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude transcript changed while loading older history",
            ));
        }
        confirm_project(&mut file, self, stamp.length)?;
        let (start, _end, rows) =
            read_backward_chunk(&mut file, self, None, older_offset, TAIL_BYTES)?;
        let mut chunk = collect_and_emit(rows, None, &mut consume)?;
        chunk.start = start;
        Ok(chunk)
    }

    /// Lazily read the tail chunk of one subagent journal. Resolves `agent` via the
    /// subagent `.meta.json` sidecar only when `agent` is `None`. Returns `Ok(None)` when
    /// no matching sidechain file exists on disk yet.
    pub(crate) fn child_history_tail(
        &self,
        tool: &str,
        parent_tool: Option<&str>,
        agent: Option<&str>,
        description: &Value,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<Option<ChildTail>> {
        self.check_origin()?;
        let session_dir = self.path.with_extension("");
        let directory = session_dir.join("subagents");
        if !directory_is_plain(&session_dir)? || !directory_is_plain(&directory)? {
            return Ok(None);
        }
        let resolved_agent = match agent {
            Some(id) if sidecars::valid_agent_id(id) => id.to_owned(),
            Some(_) => return Ok(None),
            None => {
                let mut sidecars = sidecars::Sidecars::default();
                let pending = HashMap::from([(tool.to_owned(), parent_tool.map(str::to_owned))]);
                let found = sidecars.discover(&directory, &pending)?;
                let Some((agent, _)) = found.into_iter().find(|(_, t)| t == tool) else {
                    return Ok(None);
                };
                agent
            }
        };
        let path = directory.join(format!("agent-{resolved_agent}.jsonl"));
        let Some((mut file, stamp)) = open_child_file(&path)? else {
            return Ok(None);
        };
        let meta = ChildMeta {
            agent: &resolved_agent,
            tool,
        };
        let (start, tail_eof, rows) = if stamp.length <= TAIL_BYTES {
            let (rows, offset) =
                read_raw_range(&mut file, self, Some(&meta), 0, stamp.length, false)?;
            (0, offset, rows.into_iter().map(|(_, r)| r).collect())
        } else {
            read_backward_chunk(&mut file, self, Some(&meta), stamp.length, TAIL_BYTES)?
        };
        let mut chunk = collect_and_emit(rows, Some(tool), &mut consume)?;
        chunk.start = start;
        Ok(Some(ChildTail {
            agent: resolved_agent.clone(),
            chunk,
            watched: WatchedChild {
                agent: resolved_agent,
                tool: tool.to_owned(),
                parent_tool: parent_tool.map(str::to_owned),
                description: description.clone(),
                position: Position {
                    stamp,
                    offset: tail_eof,
                },
            },
        }))
    }

    /// Read the previous chunk strictly before `older_offset` from one subagent journal.
    pub(crate) fn child_history_older(
        &self,
        tool: &str,
        agent: &str,
        older_offset: u64,
        mut consume: impl FnMut(Value) -> io::Result<()>,
    ) -> io::Result<Chunk> {
        self.check_origin()?;
        if older_offset == 0 || !sidecars::valid_agent_id(agent) {
            return Ok(Chunk {
                start: 0,
                children: Vec::new(),
                pending: Vec::new(),
            });
        }
        let session_dir = self.path.with_extension("");
        let directory = session_dir.join("subagents");
        if !directory_is_plain(&session_dir)? || !directory_is_plain(&directory)? {
            return Ok(Chunk {
                start: 0,
                children: Vec::new(),
                pending: Vec::new(),
            });
        }
        let path = directory.join(format!("agent-{agent}.jsonl"));
        let Some((mut file, stamp)) = open_child_file(&path)? else {
            return Ok(Chunk {
                start: 0,
                children: Vec::new(),
                pending: Vec::new(),
            });
        };
        if older_offset > stamp.length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude subagent transcript changed while loading older history",
            ));
        }
        let meta = ChildMeta { agent, tool };
        let (start, _end, rows) =
            read_backward_chunk(&mut file, self, Some(&meta), older_offset, TAIL_BYTES)?;
        let mut chunk = collect_and_emit(rows, Some(tool), &mut consume)?;
        chunk.start = start;
        Ok(chunk)
    }

    fn check_origin(&self) -> io::Result<()> {
        if self.origin == Origin::Ambiguous {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose the original Claude profile before opening history",
            ));
        }
        Ok(())
    }
}

struct ChildMeta<'a> {
    agent: &'a str,
    tool: &'a str,
}

fn open_root(path: &Path) -> io::Result<(File, Stamp)> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Expected a regular Claude transcript",
            ));
        }
        Err(e) => return Err(e),
    }
    let file = open_transcript(path)?;
    let stamp = Stamp::from(&file.metadata()?);
    Ok((file, stamp))
}

fn open_child_file(path: &Path) -> io::Result<Option<(File, Stamp)>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let file = match open_transcript(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let stamp = Stamp::from(&file.metadata()?);
    Ok(Some((file, stamp)))
}

/// Confirm the journal's project from the first conversation record with `cwd`, matching
/// `Header` and `Replay::read` without scanning the rest of the file.
fn confirm_project(file: &mut File, session: &Session, file_len: u64) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(file.take(file_len));
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(MAX_RECORD as u64 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if line.len() > MAX_RECORD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude transcript record exceeds 64 MiB",
            ));
        }
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if !matches!(row["type"].as_str(), Some("user" | "assistant"))
            || row["sessionId"] != session.id
            || row["isSidechain"] == true
        {
            continue;
        }
        if let Some(cwd) = row["cwd"].as_str() {
            if Path::new(cwd) != session.project {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Claude session project changed",
                ));
            }
            return Ok(());
        }
    }
}

fn find_first_newline(file: &mut File, start: u64, end: u64) -> io::Result<Option<u64>> {
    if start >= end {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut pos = start;
    let mut buf = [0u8; SCAN_BUF];
    while pos < end {
        let want = ((end - pos) as usize).min(buf.len());
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
            return Ok(Some(pos + i as u64));
        }
        pos += n as u64;
    }
    Ok(None)
}

fn find_last_newline(file: &mut File, start: u64, end: u64) -> io::Result<Option<u64>> {
    if start >= end {
        return Ok(None);
    }
    let mut hi = end;
    let mut buf = [0u8; SCAN_BUF];
    while hi > start {
        let lo = hi.saturating_sub(buf.len() as u64).max(start);
        let want = (hi - lo) as usize;
        file.seek(SeekFrom::Start(lo))?;
        file.read_exact(&mut buf[..want])?;
        if let Some(i) = buf[..want].iter().rposition(|&b| b == b'\n') {
            return Ok(Some(lo + i as u64));
        }
        hi = lo;
    }
    Ok(None)
}

/// Find the byte offset of a clean JSONL line start strictly before `end`, targeting
/// roughly `window` bytes. Doubles backward without re-scanning when a single line
/// exceeds `window`. Returns `0` when reaching the beginning of the file.
fn chunk_start(file: &mut File, end: u64, window: u64) -> io::Result<u64> {
    if end <= window {
        return Ok(0);
    }
    // Exclude byte `end - 1` so a trailing '\n' at `end - 1` never produces `start == end`.
    let mut hi = end - 1;
    let mut span = window;
    let mut first = true;
    loop {
        let lo = end.saturating_sub(span);
        // Include `lo - 1` so if `lo` is already on a line boundary we return `lo` directly.
        let search_start = lo.saturating_sub(1);
        let found = if first {
            find_first_newline(file, search_start, hi)?
        } else {
            find_last_newline(file, search_start, hi)?
        };
        if let Some(nl) = found {
            return Ok(nl + 1);
        }
        if lo == 0 {
            return Ok(0);
        }
        hi = search_start;
        span = span.saturating_mul(2);
        first = false;
    }
}

fn read_raw_range(
    file: &mut File,
    session: &Session,
    child: Option<&ChildMeta<'_>>,
    start: u64,
    end: u64,
    verify_cwd: bool,
) -> io::Result<(Vec<(u64, Value)>, u64)> {
    if start >= end {
        return Ok((Vec::new(), start));
    }
    file.seek(SeekFrom::Start(start))?;
    let mut confirmed = !verify_cwd || child.is_some();
    let mut rows = Vec::new();
    let reader = BufReader::new(file.take(end - start));
    let end_offset = records_at(reader, start, child.is_some(), |line_offset, row| {
        let Some(row) = normalize_row(session, child, line_offset, row, &mut confirmed)? else {
            return Ok(());
        };
        rows.push((line_offset, row));
        Ok(())
    })?;
    Ok((rows, end_offset))
}

fn normalize_row(
    session: &Session,
    child: Option<&ChildMeta<'_>>,
    line_offset: u64,
    mut row: Value,
    confirmed: &mut bool,
) -> io::Result<Option<Value>> {
    if !matches!(row["type"].as_str(), Some("user" | "assistant")) || row["sessionId"] != session.id
    {
        return Ok(None);
    }
    let sidechain = row["isSidechain"] == true;
    if sidechain != child.is_some() {
        return Ok(None);
    }
    if let Some(child) = child {
        if row["agentId"] != child.agent {
            return Ok(None);
        }
        row["parent_tool_use_id"] = Value::String(child.tool.to_owned());
        row["agent_id"] = Value::String(child.agent.to_owned());
        row["journal_record_offset"] = Value::from(line_offset);
    }
    if !*confirmed
        && child.is_none()
        && let Some(cwd) = row["cwd"].as_str()
    {
        if Path::new(cwd) != session.project {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Claude session project changed",
            ));
        }
        *confirmed = true;
    }
    row["session_id"] = Value::String(session.id.clone());
    if let Some(result) = row.as_object_mut().and_then(|r| r.remove("toolUseResult")) {
        row["tool_use_result"] = result;
    }
    Ok(Some(row))
}

fn has_user_text(content: &Value) -> bool {
    if let Some(s) = content.as_str() {
        return !s.is_empty();
    }
    content.as_array().is_some_and(|blocks| {
        blocks
            .iter()
            .any(|b| b["type"] == "text" && b["text"].as_str().is_some_and(|text| !text.is_empty()))
    })
}

fn has_tool_result(content: &Value) -> bool {
    content
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
}

/// True when `row` starts a fresh user turn (text prompt, not a `tool_result` reply),
/// making it a clean chunk boundary where decoder and turn state match a full read.
fn is_turn_start(row: &Value) -> bool {
    row["type"] == "user"
        && !has_tool_result(&row["message"]["content"])
        && has_user_text(&row["message"]["content"])
}

fn row_has_visible_content(row: &Value) -> bool {
    let content = &row["message"]["content"];
    match row["type"].as_str() {
        Some("user") => has_user_text(content) || has_tool_result(content),
        Some("assistant") => content.as_array().is_some_and(|blocks| {
            blocks.iter().any(|b| {
                b["type"] == "tool_use"
                    || (b["type"] == "text" && b["text"].is_string())
                    || (b["type"] == "thinking"
                        && b["thinking"].as_str().is_some_and(|t| !t.trim().is_empty()))
            })
        }),
        _ => false,
    }
}

fn unmatched_tool_results<'a>(rows: impl Iterator<Item = &'a Value>) -> bool {
    let mut seen_uses = HashSet::new();
    for row in rows {
        let Some(blocks) = row["message"]["content"].as_array() else {
            continue;
        };
        match row["type"].as_str() {
            Some("assistant") => {
                for b in blocks {
                    if b["type"] == "tool_use"
                        && let Some(id) = b["id"].as_str()
                    {
                        seen_uses.insert(id);
                    }
                }
            }
            Some("user") => {
                for b in blocks {
                    if b["type"] == "tool_result"
                        && let Some(id) = b["tool_use_id"].as_str()
                        && !seen_uses.contains(id)
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Snap the start of a non-zero chunk forward to the first clean turn boundary when one
/// exists inside the chunk; otherwise drop leading unmatched `tool_result` rows so they
/// stay paired with their `tool_use` in the preceding chunk.
fn snap_chunk_start(
    mut rows: Vec<(u64, Value)>,
    raw_start: u64,
    following: &[Vec<(u64, Value)>],
) -> (u64, Vec<(u64, Value)>) {
    if raw_start == 0 || rows.is_empty() {
        return (raw_start, rows);
    }
    let suffix_matches = |rows: &[(u64, Value)]| {
        !unmatched_tool_results(
            rows.iter()
                .map(|(_, r)| r)
                .chain(following.iter().rev().flatten().map(|(_, r)| r)),
        )
    };
    let turn_idx = if following.is_empty() {
        rows.iter()
            .enumerate()
            .find_map(|(i, (_, r))| (is_turn_start(r) && suffix_matches(&rows[i..])).then_some(i))
    } else {
        rows.iter()
            .enumerate()
            .rev()
            .find_map(|(i, (_, r))| (is_turn_start(r) && suffix_matches(&rows[i..])).then_some(i))
    };
    if let Some(i) = turn_idx {
        let start = rows[i].0;
        return (start, rows.split_off(i));
    }
    if !suffix_matches(&rows)
        && let Some(i) = (1..rows.len()).find(|&i| suffix_matches(&rows[i..]))
    {
        let start = rows[i].0;
        return (start, rows.split_off(i));
    }
    (raw_start, rows)
}

/// Read backward from `end` in `window`-sized steps until we have at least one visible
/// conversation item and (within `MAX_TOOL_PAIR_BACKSCAN`) no unmatched leading
/// `tool_result`, or until reaching byte 0.
fn read_backward_chunk(
    file: &mut File,
    session: &Session,
    child: Option<&ChildMeta<'_>>,
    end: u64,
    window: u64,
) -> io::Result<(u64, u64, Vec<Value>)> {
    let mut cur_end = end;
    let mut tail_eof = None;
    let mut chunks: Vec<Vec<(u64, Value)>> = Vec::new();
    let mut actual_start;
    let mut scanned = 0u64;

    loop {
        let raw_start = chunk_start(file, cur_end, window)?;
        scanned = scanned.saturating_add(cur_end.saturating_sub(raw_start));
        let (rows, end_offset) =
            read_raw_range(file, session, child, raw_start, cur_end, raw_start == 0)?;
        if tail_eof.is_none() {
            tail_eof = Some(end_offset);
        }
        let (snapped_start, snapped_rows) = snap_chunk_start(rows, raw_start, &chunks);
        actual_start = snapped_start;
        if !snapped_rows.is_empty() {
            chunks.push(snapped_rows);
        }
        if actual_start == 0 {
            break;
        }
        let has_visible = chunks
            .iter()
            .rev()
            .flatten()
            .any(|(_, r)| row_has_visible_content(r));
        // Root journals align to a UserMessage turn boundary when within the backscan
        // cap. Subagent journals typically have no user prompts after byte 0, so they
        // stop as soon as visible items have no unmatched leading tool_result.
        let aligned = child.is_some()
            || chunks
                .last()
                .and_then(|c| c.first())
                .is_some_and(|(_, r)| is_turn_start(r));
        let unmatched = unmatched_tool_results(chunks.iter().rev().flatten().map(|(_, r)| r));
        if has_visible && ((aligned && !unmatched) || scanned >= MAX_TOOL_PAIR_BACKSCAN) {
            break;
        }
        // Step back from `actual_start` (not `raw_start`) so any dropped prefix stays in
        // `[0..actual_start)` and is never skipped.
        cur_end = actual_start;
    }

    let combined: Vec<Value> = chunks
        .into_iter()
        .rev()
        .flat_map(|c| c.into_iter().map(|(_, r)| r))
        .collect();
    Ok((actual_start, tail_eof.unwrap_or(actual_start), combined))
}

fn spawned_child(row: &Value) -> Option<(String, String, Value, bool)> {
    row["tool_use_result"]["agentId"]
        .as_str()
        .filter(|id| sidecars::valid_agent_id(id))
        .zip(
            row["message"]["content"]
                .as_array()
                .and_then(|blocks| blocks.iter().find_map(|b| b["tool_use_id"].as_str())),
        )
        .map(|(agent, tool)| {
            (
                agent.to_owned(),
                tool.to_owned(),
                row["tool_use_result"]["description"].clone(),
                row["tool_use_result"]["status"] == "async_launched",
            )
        })
}

fn collect_and_emit(
    rows: Vec<Value>,
    enclosing_tool: Option<&str>,
    consume: &mut impl FnMut(Value) -> io::Result<()>,
) -> io::Result<Chunk> {
    let mut children = Vec::new();
    let mut seen_tools = HashSet::new();
    let mut pending: HashMap<String, Option<String>> = HashMap::new();
    for row in rows {
        let spawned = spawned_child(&row);
        for tool in sidecars::agent_calls(&row) {
            if !seen_tools.contains(tool) {
                pending.insert(tool.to_owned(), enclosing_tool.map(str::to_owned));
            }
        }
        consume(row)?;
        if let Some((agent, tool, description, active)) = spawned {
            pending.remove(&tool);
            if seen_tools.insert(tool.clone()) {
                children.push(ChildRef {
                    agent,
                    tool,
                    parent_tool: enclosing_tool.map(str::to_owned),
                    description,
                    active,
                });
            }
        }
    }
    Ok(Chunk {
        start: 0,
        children,
        pending: pending.into_iter().collect(),
    })
}

struct Replay<'a> {
    session: &'a Session,
    links: &'a mut Links,
    consume: &'a mut dyn FnMut(Value) -> io::Result<()>,
}

impl Replay<'_> {
    fn read_children(&mut self) -> io::Result<Option<String>> {
        if self.links.children.is_empty() && self.links.pending.is_empty() {
            return Ok(None);
        }
        let session_dir = self.session.path.with_extension("");
        let directory = session_dir.join("subagents");
        if !directory_is_plain(&session_dir)? || !directory_is_plain(&directory)? {
            return Ok(self
                .links
                .children
                .iter()
                .find(|c| c.position.is_some())
                .map(|c| c.tool.clone()));
        }
        let mut known = std::mem::take(&mut self.links.children);
        let mut index = 0;
        loop {
            // Reading a child can discover additional nested jobs in this same directory.
            for child in &mut known[index..] {
                let path = directory.join(format!("agent-{}.jsonl", child.agent));
                let mut position = child.position;
                match self.read(&path, Some(child), &mut position) {
                    Ok(true) => child.position = position,
                    Ok(false) => {
                        let tool = child.tool.clone();
                        known.append(&mut self.links.children);
                        self.links.children = known;
                        return Ok(Some(tool));
                    }
                    Err(e) => {
                        known.append(&mut self.links.children);
                        self.links.children = known;
                        return Err(e);
                    }
                }
            }
            if !self.links.pending.is_empty() {
                let found = self
                    .links
                    .sidecars
                    .discover(&directory, &self.links.pending)?;
                for (agent, tool) in found {
                    if let Some(parent_tool) = self.links.pending.remove(&tool) {
                        self.links.child(agent, tool, parent_tool, Value::Null);
                    }
                }
            }
            if self.links.children.is_empty() {
                break;
            }
            index = known.len();
            known.append(&mut self.links.children);
        }
        self.links.children = known;
        Ok(None)
    }

    fn read(
        &mut self,
        path: &Path,
        child: Option<&Child>,
        position: &mut Option<Position>,
    ) -> io::Result<bool> {
        // One stat for a quiet journal, including a partially written last line.
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => {
                if position.is_some_and(|p| p.stamp == Stamp::from(&m)) {
                    return Ok(true);
                }
            }
            Ok(_) if child.is_some() => return Ok(position.is_none()),
            Err(e) if child.is_some() && e.kind() == io::ErrorKind::NotFound => {
                return Ok(position.is_none());
            }
            Err(e) => return Err(e),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Expected a regular Claude transcript",
                ));
            }
        }
        let mut file = match open_transcript(path) {
            Err(e) if child.is_some() && e.kind() == io::ErrorKind::NotFound => {
                return Ok(position.is_none());
            }
            other => other?,
        };
        // Use the identity and size of the opened file. Appends during this read belong to
        // the next tick, so a writer splitting a JSON record cannot advance our cursor.
        let stamp = Stamp::from(&file.metadata()?);
        if position.is_some_and(|p| {
            p.stamp.device != stamp.device
                || p.stamp.inode != stamp.inode
                || stamp.length <= p.stamp.length && stamp != p.stamp
        }) {
            return Ok(false);
        }
        let start = position.map_or(0, |p| p.offset);
        if start > 0 {
            file.seek(SeekFrom::Start(start))?;
        }
        if position.is_none()
            && let Some(c) = child
        {
            (self.consume)(
                serde_json::json!({"type":"system","subtype":"task_started","task_type":"local_agent",
                "task_id":c.agent, "session_id":self.session.id, "tool_use_id":c.tool,
                "description":c.description, "parent_tool_use_id":c.parent_tool}),
            )?;
        }
        let mut confirmed = start > 0;
        let meta = child.map(|c| ChildMeta {
            agent: &c.agent,
            tool: &c.tool,
        });
        let reader = BufReader::new(file.take(stamp.length - start));
        let offset = records_at(reader, start, child.is_some(), |line_offset, row| {
            let Some(row) = normalize_row(
                self.session,
                meta.as_ref(),
                line_offset,
                row,
                &mut confirmed,
            )?
            else {
                return Ok(());
            };
            // Follow only the named child of this tool result. The outputFile
            // field may point outside the profile and must never be opened.
            let spawned = spawned_child(&row);
            for tool in sidecars::agent_calls(&row) {
                self.links
                    .pending
                    .insert(tool.to_owned(), child.map(|c| c.tool.clone()));
            }
            (self.consume)(row)?;
            if let Some((agent, tool, description, _active)) = spawned {
                self.links
                    .child(agent, tool, child.map(|c| c.tool.clone()), description);
            }
            Ok(())
        })?;
        *position = Some(Position { stamp, offset });
        Ok(true)
    }
}
