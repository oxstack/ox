//! Explicit local enrollment for the stock OpenCode runtime experiment.
mod observer;

use observer::Observer;
use ox_desk_core::{
    host_protocol::{AskView, Scope, SessionView, Timeline},
    links::LinkEvent,
    runtime::{Billing, RequestId},
    store::{
        Profile as StoreProfile, Store,
        opencode::{Command, Event},
    },
};
use ox_host::opencode::{
    Decision, Error, Owner, Profile,
    runtime::{Begun, Phase, RouteRuntime},
};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, sync_channel},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Poll interval when the SSE event stream is unavailable (fallback mode) and
/// minimum coalescing gap between consecutive SSE-dirty refreshes of one session.
const ACTIVE_REFRESH: Duration = Duration::from_millis(250);
/// Slow safety reconcile interval while the SSE event stream is connected:
/// streaming text arrives via `Event::StreamText` and non-text state changes
/// (tool updates, permissions, questions, session idle) trigger immediate dirty
/// refreshes instead of unconditional 4 Hz full-history HTTP polling.
const SSE_RECONCILE_REFRESH: Duration = Duration::from_secs(2);
const DISPLAY_REFRESH: Duration = Duration::from_millis(50);

pub(super) fn open(
    scope: &Scope,
    host_id: String,
    state: &Path,
    config: &crate::runtime::RuntimeConfig,
    ephemeral: bool,
    receive: impl Fn(LinkEvent) + Send + 'static,
) -> io::Result<Store> {
    let Billing::Api(alias) = &scope.route.billing else {
        return Err(io::Error::other(
            "Hosted OpenCode requires an exact OX API alias",
        ));
    };
    if !config.installed(ox_desk_core::runtime::Runtime::OpenCode) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Install OpenCode on this host, then try again.",
        ));
    }
    let owner = Owner::new(host_id, &scope.project, alias.clone()).map_err(io::Error::other)?;
    let profile = Profile::prepare(state, owner.clone()).map_err(io::Error::other)?;
    let profile = if ephemeral {
        profile.tool_free()
    } else {
        profile
    };
    let transcript_cache_dir = (!ephemeral).then(|| profile.state_home().join("ox-transcripts"));
    let ox = config.ox.clone();
    let path = config.path.clone();
    let stock_clients = if ephemeral {
        None
    } else {
        config.stock_clients.clone()
    };
    let (tx, rx) = sync_channel(32);
    thread::Builder::new()
        .name("ox-opencode-route".into())
        .spawn(move || {
            let deliver = |event| receive(LinkEvent::OpenCode(event));
            let runtime = match RouteRuntime::start(&ox, profile, &path, stock_clients.as_deref()) {
                Ok(runtime) => runtime,
                Err(error) => {
                    deliver(Event::Closed(format!(
                        "Could not start OpenCode. Check the local CLI install and API route. {error}"
                    )));
                    return;
                }
            };
            let worker = Worker {
                runtime,
                owner,
                transcript_cache_dir,
                active: HashSet::new(),
                cached: HashMap::new(),
                pending_dirty: HashSet::new(),
                last_refreshed: HashMap::new(),
                observer: Observer::default(),
                deliver: &deliver,
            };
            if let Err(error) = worker.run(&rx) {
                deliver(Event::Closed(error.to_string()));
            }
        })?;
    let mut store = Store::open_opencode(
        StoreProfile {
            project: scope.project.clone(),
            route: scope.route.clone(),
            provider: "opencode".into(),
        },
        tx,
    );
    store.use_preferences_in(config.desktop.clone());
    store.load_titles(&config.desktop.join("titles"));
    Ok(store)
}

struct Cached {
    session: SessionView,
    timeline: Timeline,
    asks: Vec<AskView>,
    before: Option<String>,
}

struct Worker<'a> {
    runtime: RouteRuntime,
    owner: Owner,
    transcript_cache_dir: Option<PathBuf>,
    active: HashSet<Uuid>,
    cached: HashMap<Uuid, Cached>,
    pending_dirty: HashSet<Uuid>,
    last_refreshed: HashMap<Uuid, Instant>,
    observer: Observer,
    deliver: &'a dyn Fn(Event),
}

impl Worker<'_> {
    fn run(mut self, rx: &Receiver<(String, Command)>) -> Result<(), Error> {
        let rows = self.runtime.catalog(&self.owner)?;
        self.active
            .extend(rows.iter().filter_map(|(id, _, receipt)| {
                receipt
                    .filter(|receipt| in_progress(receipt.phase))
                    .map(|_| *id)
            }));
        (self.deliver)(Event::Writer(self.runtime.writer_group()));
        (self.deliver)(Event::Ready(
            rows.into_iter().map(|(_, row, _)| row).collect(),
        ));
        let mut next_refresh = Instant::now();
        let mut next_display = next_refresh;
        loop {
            let message = if self.active.is_empty() {
                match rx.recv() {
                    Ok(message) => Some(message),
                    Err(_) => break,
                }
            } else {
                match rx.recv_timeout(
                    next_refresh
                        .min(next_display)
                        .saturating_duration_since(Instant::now()),
                ) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            };
            if let Some((key, command)) = message {
                let result = self.command(command).map_err(|error| error.to_string());
                (self.deliver)(Event::Finished { key, result });
            }
            if !self.active.is_empty() && Instant::now() >= next_display {
                if self.refresh_observations()? {
                    next_refresh = Instant::now() + self.refresh_interval();
                }
                next_display = Instant::now() + DISPLAY_REFRESH;
            }
            if !self.active.is_empty() && Instant::now() >= next_refresh {
                let interval = self.refresh_interval();
                let active: Vec<_> = self.active.iter().copied().collect();
                for id in active {
                    if self
                        .last_refreshed
                        .get(&id)
                        .is_none_or(|last| last.elapsed() >= interval)
                    {
                        self.refresh(id, false)?;
                    }
                }
                next_refresh = Instant::now() + self.refresh_interval();
            }
        }
        Ok(())
    }

    fn command(&mut self, cmd: Command) -> Result<Option<String>, Error> {
        let owner = &self.owner;
        match cmd {
            Command::Select(id) => {
                let id = id.parse().map_err(|_| Error::UnknownSession)?;
                if !self.cached.contains_key(&id) || self.active.contains(&id) {
                    self.refresh(id, false)?;
                }
            }
            Command::LoadOlder(id) => {
                let id = id.parse().map_err(|_| Error::UnknownSession)?;
                self.load_older(id)?;
            }
            Command::Reserve(title, access) => {
                let id = Uuid::new_v4();
                let title: String = title.trim().chars().take(100).collect();
                let title = if title.is_empty() {
                    "Moved session"
                } else {
                    title.as_str()
                };
                self.runtime.create(owner, id, title, access)?;
                self.refresh(id, false)?;
                return Ok(Some(id.to_string()));
            }
            Command::Send {
                id,
                text,
                images,
                access,
                context,
            } => {
                let new = id.is_none();
                let id = id
                    .as_deref()
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| Error::UnknownSession)?
                    .unwrap_or_else(Uuid::new_v4);
                if new {
                    // A handoff's first turn is titled by its request, not the carried block.
                    let request = ox_desk_core::handoff::split_claude_turn(&text)
                        .map_or(text.as_str(), |(_, request)| request);
                    let title: String = request
                        .lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("New OpenCode session")
                        .trim()
                        .chars()
                        .take(100)
                        .collect();
                    let title = if title.is_empty() {
                        "New OpenCode session".to_owned()
                    } else {
                        title
                    };
                    self.runtime.create(owner, id, &title, access)?;
                }
                let previous = self
                    .runtime
                    .receipt(owner, id)?
                    .map_or(0, |receipt| receipt.sequence);
                let sequence = previous.checked_add(1).ok_or(Error::ConflictingSend)?;
                if self.observer.poll(&self.runtime, owner, &self.active) {
                    (self.deliver)(Event::StreamLost);
                }
                self.observer.connect(&self.runtime, owner);
                let sent = match self.runtime.begin_with_images(
                    owner,
                    id,
                    sequence,
                    &text,
                    &images,
                    context.as_deref(),
                ) {
                    Ok(Begun::Ready(turn)) => {
                        let _ = self.refresh(id, false);
                        self.runtime.prompt_with_images(
                            &self.owner,
                            id,
                            &turn,
                            &text,
                            &images,
                            context.as_deref(),
                        )
                    }
                    Ok(Begun::Sent(receipt)) => Ok(receipt),
                    Err(error) => Err(error),
                };
                match sent {
                    Ok(_) | Err(Error::AmbiguousSend) => {
                        self.active.insert(id);
                        // The controller fenced the native request on disk. A dropped
                        // snapshot does not authorize another send on this session.
                        let _ = self.refresh(id, false);
                    }
                    Err(error) => {
                        if new {
                            let _ = self.refresh(id, false);
                        }
                        return Err(error);
                    }
                }
                return Ok(new.then(|| id.to_string()));
            }
            Command::Answer(thread, request, token, choice) => {
                let id = thread.parse().map_err(|_| Error::UnknownSession)?;
                let result = match (&request, choice) {
                    // Stock names a question `que_` in OpenCode 1 and a form
                    // `frm_` in OpenCode 2.
                    (RequestId::Text(id_text), 0)
                        if id_text.starts_with("que_") || id_text.starts_with("frm_") =>
                    {
                        self.runtime
                            .answer_question(owner, id, &request, &token, None)
                    }
                    (_, 0) => self
                        .runtime
                        .answer(owner, id, &request, &token, Decision::AllowOnce),
                    (_, 1) => {
                        self.runtime
                            .answer(owner, id, &request, &token, Decision::AllowAlways)
                    }
                    (_, 2) => self
                        .runtime
                        .answer(owner, id, &request, &token, Decision::Reject),
                    _ => return Err(Error::UnknownPermission),
                };
                self.refresh(id, false)?;
                result?;
            }
            Command::AnswerQuestions(thread, request, token, answers) => {
                let id = thread.parse().map_err(|_| Error::UnknownSession)?;
                let result =
                    self.runtime
                        .answer_question(owner, id, &request, &token, Some(&answers));
                self.refresh(id, false)?;
                result?;
            }
            Command::Stop(id, sequence) => {
                let id = id.parse().map_err(|_| Error::UnknownSession)?;
                let result = self.runtime.stop(owner, id, sequence);
                self.refresh(id, false)?;
                result?;
            }
            Command::SetAccess(id, access) => {
                let id = id.parse().map_err(|_| Error::UnknownSession)?;
                let result = self.runtime.set_access(owner, id, access);
                self.refresh(id, false)?;
                result?;
            }
            Command::End(id) => {
                let id = id.parse().map_err(|_| Error::UnknownSession)?;
                if let Some(receipt) = self
                    .runtime
                    .receipt(owner, id)?
                    .filter(|receipt| in_progress(receipt.phase))
                {
                    let result = self.runtime.stop(owner, id, receipt.sequence);
                    // Publish where the turn stopped before the session leaves.
                    let _ = self.refresh(id, false);
                    result?;
                }
                self.active.remove(&id);
                self.cached.remove(&id);
                self.pending_dirty.remove(&id);
                self.last_refreshed.remove(&id);
                self.runtime.close(id);
            }
        }
        Ok(None)
    }

    fn refresh_interval(&self) -> Duration {
        if self.observer.is_connected() {
            SSE_RECONCILE_REFRESH
        } else {
            ACTIVE_REFRESH
        }
    }

    fn refresh_observations(&mut self) -> Result<bool, Error> {
        let disconnected = self.observer.poll(&self.runtime, &self.owner, &self.active);
        if disconnected {
            let active: Vec<_> = self.active.iter().copied().collect();
            for id in active {
                self.refresh(id, false)?;
            }
            (self.deliver)(Event::StreamLost);
        }
        self.observer.connect(&self.runtime, &self.owner);
        let dirty = self
            .observer
            .take_dirty(&self.runtime, &self.owner, &self.active);
        self.pending_dirty.extend(dirty);
        self.pending_dirty.retain(|id| self.active.contains(id));
        let missing = self
            .observer
            .unknown_parts(|id, part| known_part(&self.cached, id, part));
        for id in missing {
            self.refresh(id, false)?;
        }
        let due_dirty: Vec<_> = self
            .pending_dirty
            .iter()
            .copied()
            .filter(|id| {
                self.last_refreshed
                    .get(id)
                    .is_none_or(|last| last.elapsed() >= ACTIVE_REFRESH)
            })
            .collect();
        for id in due_dirty {
            self.refresh(id, false)?;
        }
        self.observer.flush(
            |id, part| known_part(&self.cached, id, part),
            |id, part, delta| {
                (self.deliver)(Event::StreamText {
                    thread: id.to_string(),
                    part: part.to_owned(),
                    delta,
                })
            },
        );
        Ok(disconnected)
    }

    /// Page older OpenCode messages directly from the cached cursor without
    /// re-fetching the newest 50 messages, status, and pending asks.
    fn load_older(&mut self, id: Uuid) -> Result<(), Error> {
        let Some(cached) = self.cached.get(&id) else {
            return self.refresh(id, true);
        };
        let Some(cursor) = cached.before.clone() else {
            return Ok(());
        };
        let mut page = self.runtime.history(&self.owner, id, 50, Some(&cursor))?;
        let cached = self.cached.get_mut(&id).expect("cached session");
        if !page.transcript.items.is_empty() {
            cached.timeline.items.splice(..0, page.transcript.items);
            ox_host::opencode::runtime::rebuild_reviews(&mut cached.timeline);
        }
        if !page.transcript.detail["usage"].is_null() {
            cached.timeline.detail["usage"] = page.transcript.detail["usage"].take();
        }
        cached.before = page.before;
        cached.timeline.detail["older"] = serde_json::json!(cached.before.is_some());
        let sequence = self
            .runtime
            .receipt(&self.owner, id)?
            .map(|receipt| receipt.sequence);
        let (session_clone, timeline_clone, asks_clone) = {
            let cached = self.cached.get(&id).expect("cached session");
            (
                cached.session.clone(),
                cached.timeline.clone(),
                cached.asks.clone(),
            )
        };
        self.persist_transcript_snapshot(id);
        (self.deliver)(Event::Snapshot {
            session: Box::new(session_clone),
            transcript: timeline_clone,
            asks: asks_clone,
            sequence,
        });
        Ok(())
    }

    fn refresh(&mut self, id: Uuid, older: bool) -> Result<(), Error> {
        let mut snapshot = self.runtime.read(&self.owner, id)?;
        self.last_refreshed.insert(id, Instant::now());
        self.pending_dirty.remove(&id);
        if snapshot
            .receipt
            .is_some_and(|receipt| in_progress(receipt.phase))
        {
            self.active.insert(id);
        } else {
            self.active.remove(&id);
        }
        let mut before = snapshot.before.take();
        if !older
            && let Some(cached) = self.cached.get(&id)
            && tail_matches_cached(
                &snapshot.session,
                &snapshot.transcript,
                &snapshot.asks,
                before.as_deref(),
                cached,
            )
        {
            return Ok(());
        }
        if let Some(cached) = self.cached.get(&id) {
            before = extend_history(&mut snapshot.transcript, before, cached);
        }
        if older && let Some(cursor) = &before {
            let mut page = self.runtime.history(&self.owner, id, 50, Some(cursor))?;
            page.transcript.items.append(&mut snapshot.transcript.items);
            snapshot.transcript.items = page.transcript.items;
            ox_host::opencode::runtime::rebuild_reviews(&mut snapshot.transcript);
            if !page.transcript.detail["usage"].is_null() {
                snapshot.transcript.detail["usage"] = page.transcript.detail["usage"].take();
            }
            before = page.before;
        }
        snapshot.transcript.detail["older"] = serde_json::json!(before.is_some());
        if self.cached.get(&id).is_some_and(|cached| {
            cached.session == snapshot.session
                && cached.timeline == snapshot.transcript
                && cached.asks == snapshot.asks
                && cached.before == before
        }) {
            return Ok(());
        }
        self.cached.insert(
            id,
            Cached {
                session: snapshot.session.clone(),
                timeline: snapshot.transcript.clone(),
                asks: snapshot.asks.clone(),
                before,
            },
        );
        self.persist_transcript_snapshot(id);
        (self.deliver)(Event::Snapshot {
            session: Box::new(snapshot.session),
            transcript: snapshot.transcript,
            asks: snapshot.asks,
            sequence: snapshot.receipt.map(|receipt| receipt.sequence),
        });
        Ok(())
    }

    fn persist_transcript_snapshot(&self, id: Uuid) {
        // Private review and side-chat turns never feed transcript search.
        let Some(dir) = &self.transcript_cache_dir else {
            return;
        };
        const MAX_SNAPSHOT_TEXT_BYTES: usize = 48 * 1024;
        let Some(cached) = self.cached.get(&id) else {
            return;
        };
        if fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .is_err()
        {
            return;
        }
        let mut text = String::new();
        for item in &cached.timeline.items {
            if item.role == "system" {
                continue;
            }
            let raw = if item.role == "user" {
                item.text
                    .split("\n\n<ox-context>\n")
                    .next()
                    .unwrap_or(&item.text)
            } else {
                item.text.as_str()
            };
            push_bounded_piece(&mut text, raw, MAX_SNAPSHOT_TEXT_BYTES);
            for key in ["command", "output", "query"] {
                if let Some(s) = item.detail[key].as_str() {
                    push_bounded_piece(&mut text, s, MAX_SNAPSHOT_TEXT_BYTES);
                }
            }
            if text.len() >= MAX_SNAPSHOT_TEXT_BYTES {
                break;
            }
        }
        let id_str = id.to_string();
        let payload = serde_json::json!({
            "version": 1,
            "id": id_str,
            "project": self.owner.project(),
            "alias": self.owner.billing_alias(),
            "title": cached.session.title,
            "parent": cached.session.parent,
            "updated_at": cached.session.updated_at,
            "text": text,
        });
        let path = dir.join(format!("{id_str}.json"));
        let _ = ox_desk_core::state_file::write_json(&path, &payload);
    }
}

fn push_bounded_piece(buf: &mut String, piece: &str, max_bytes: usize) {
    let trimmed = piece.trim();
    if trimmed.is_empty() || buf.len() >= max_bytes {
        return;
    }
    if !buf.is_empty() {
        buf.push('\n');
    }
    let remain = max_bytes.saturating_sub(buf.len());
    if trimmed.len() <= remain {
        buf.push_str(trimmed);
    } else {
        let mut end = remain;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&trimmed[..end]);
    }
}

fn known_part(cached: &HashMap<Uuid, Cached>, id: Uuid, part: &str) -> bool {
    cached.get(&id).is_some_and(|cached| {
        cached.timeline.detail["active"]
            .as_str()
            .is_some_and(|turn| {
                cached
                    .timeline
                    .items
                    .iter()
                    .rev()
                    .any(|p| p.id == part && p.role == "assistant" && p.turn == turn)
            })
    })
}

fn in_progress(phase: Phase) -> bool {
    matches!(phase, Phase::Pending | Phase::Cancelling)
}

fn extend_history(
    timeline: &mut Timeline,
    before: Option<String>,
    cached: &Cached,
) -> Option<String> {
    if let Some(first) = timeline.items.first()
        && let Some(index) = cached
            .timeline
            .items
            .iter()
            .position(|item| item.id == first.id && item.turn == first.turn)
    {
        timeline
            .items
            .splice(..0, cached.timeline.items[..index].iter().cloned());
        ox_host::opencode::runtime::rebuild_reviews(timeline);
        return cached.before.clone();
    }
    before
}

/// Fast-path equality check before splicing older cached history and running
/// `rebuild_reviews`: when the recent tail page, session metadata, asks, and
/// non-derived detail keys all match `cached`, splicing older items would
/// produce an identical timeline, so skip cloning older pages altogether.
fn tail_matches_cached(
    session: &SessionView,
    tail: &Timeline,
    asks: &[AskView],
    tail_before: Option<&str>,
    cached: &Cached,
) -> bool {
    if cached.session != *session || cached.asks != asks {
        return false;
    }
    let (start_index, effective_before) = match tail.items.first() {
        Some(first) => {
            let Some(index) = cached
                .timeline
                .items
                .iter()
                .position(|item| item.id == first.id && item.turn == first.turn)
            else {
                return false;
            };
            (index, cached.before.as_deref())
        }
        None => (0, tail_before),
    };
    if cached.before.as_deref() != effective_before {
        return false;
    }
    if cached.timeline.items.len() - start_index != tail.items.len()
        || cached.timeline.items[start_index..] != tail.items[..]
    {
        return false;
    }
    detail_matches_ignoring_derived(
        &cached.timeline.detail,
        &tail.detail,
        effective_before.is_some(),
    )
}

fn detail_matches_ignoring_derived(
    cached: &serde_json::Value,
    tail: &serde_json::Value,
    has_older: bool,
) -> bool {
    let (Some(cached_obj), Some(tail_obj)) = (cached.as_object(), tail.as_object()) else {
        return cached == tail;
    };
    if cached_obj.get("older").and_then(serde_json::Value::as_bool) != Some(has_older) {
        return false;
    }
    for (key, value) in cached_obj {
        if key == "reviews" || key == "older" {
            continue;
        }
        if tail_obj.get(key) != Some(value) {
            return false;
        }
    }
    for (key, value) in tail_obj {
        if key == "reviews" || key == "older" {
            continue;
        }
        if cached_obj.get(key) != Some(value) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::TimelineItem;
    use serde_json::json;

    fn item(turn: &str, id: &str, text: &str) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            turn: turn.into(),
            role: "assistant".into(),
            text: text.into(),
            detail: json!({}),
            revision: 1,
        }
    }

    fn session(status: &str) -> SessionView {
        SessionView {
            id: "s1".into(),
            title: "T".into(),
            parent: None,
            status: status.into(),
            updated_at: 0,
            capabilities: Vec::new(),
            detail: json!({}),
        }
    }

    #[test]
    fn unchanged_tail_matches_cached_with_older_prefix_and_ignores_derived_reviews() {
        let cached = Cached {
            session: session("running"),
            timeline: Timeline {
                items: vec![
                    item("t1", "old_1", "older page"),
                    item("t2", "recent_1", "hello"),
                    item("t2", "recent_2", "world"),
                ],
                detail: json!({
                    "active": "t2",
                    "older": true,
                    "reviews": {"files": [{"path": "from_old_page.rs"}]}
                }),
                hidden: 0,
                synced: Default::default(),
            },
            asks: Vec::new(),
            before: Some("cursor_older".into()),
        };
        let tail = Timeline {
            items: vec![
                item("t2", "recent_1", "hello"),
                item("t2", "recent_2", "world"),
            ],
            detail: json!({
                "active": "t2",
                "reviews": {"files": []}
            }),
            hidden: 0,
            synced: Default::default(),
        };
        assert!(tail_matches_cached(
            &session("running"),
            &tail,
            &[],
            Some("cursor_recent"),
            &cached
        ));

        // Changing a tail item, session status, or non-derived detail key invalidates the fast path.
        let mut changed_tail = tail.clone();
        changed_tail.items[1].text = "world!".into();
        assert!(!tail_matches_cached(
            &session("running"),
            &changed_tail,
            &[],
            Some("cursor_recent"),
            &cached
        ));
        assert!(!tail_matches_cached(
            &session("idle"),
            &tail,
            &[],
            Some("cursor_recent"),
            &cached
        ));
        let mut changed_detail = tail;
        changed_detail.detail["active"] = json!(null);
        assert!(!tail_matches_cached(
            &session("running"),
            &changed_detail,
            &[],
            Some("cursor_recent"),
            &cached
        ));
    }
}
