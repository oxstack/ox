//! Bounded, volatile text and state-change observations from one authenticated
//! owner event feed.
use ox_host::opencode::{Event, Owner, runtime::RouteRuntime};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const QUEUE_FRAMES: usize = 128;
const MAX_PART_BYTES: usize = 1024 * 1024;
const MAX_FRAGMENT_BYTES: usize = 32 * 1024;
const MAX_OPEN_PARTS: usize = 128;
const MAX_DIRTY_SESSIONS: usize = 128;
const RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct DirtySessions {
    all: bool,
    sessions: HashSet<String>,
}

impl DirtySessions {
    fn mark_all(&mut self) {
        self.all = true;
        self.sessions.clear();
    }

    fn mark_session(&mut self, session: String) {
        if self.all {
            return;
        }
        if self.sessions.len() >= MAX_DIRTY_SESSIONS {
            self.mark_all();
        } else {
            self.sessions.insert(session);
        }
    }
}

#[derive(Default)]
pub(super) struct Observer {
    input: Option<Receiver<Frame>>,
    dirty: Option<Arc<Mutex<DirtySessions>>>,
    retry: Option<Instant>,
    parts: HashMap<(Uuid, String), Text>,
}

struct Text {
    message: String,
    bytes: usize,
    unsent: String,
    requested_refresh: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Open,
    Close,
    Fragment(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    session: String,
    message: String,
    part: String,
    change: Change,
}

#[derive(Debug, PartialEq, Eq)]
enum ObservedEvent {
    Ignore,
    /// Streaming text open or delta (does not require an immediate full HTTP read).
    Text(Frame),
    /// Text part closed: flush final text state AND mark the session dirty so
    /// the host reconciles committed history promptly.
    TextAndDirty(Frame),
    /// Non-text state change (tool part, permission/question ask, session status,
    /// message update, etc.) for one native session ID.
    DirtySession(String),
    /// Global or session-less state change (or server restart/dispose): mark all
    /// active sessions dirty.
    DirtyAll,
}

fn event_session_id(event: &Event) -> Option<&str> {
    let p = &event.properties;
    p["sessionID"]
        .as_str()
        .or_else(|| p["part"]["sessionID"].as_str())
        .or_else(|| p["info"]["sessionID"].as_str())
        .filter(|id| !id.is_empty() && id.len() <= 256)
}

fn classify_event(event: &Event) -> ObservedEvent {
    match event.name.as_str() {
        "server.connected" | "server.heartbeat" => return ObservedEvent::Ignore,
        "server.instance.disposed" => return ObservedEvent::DirtyAll,
        _ => {}
    }
    let p = &event.properties;
    let session = event_session_id(event);
    match event.name.as_str() {
        "message.part.updated" => {
            let part = &p["part"];
            if part["type"] == "text"
                && part["synthetic"] != true
                && let (Some(session), Some(message), Some(part_id)) =
                    (session, part["messageID"].as_str(), part["id"].as_str())
                && [session, message, part_id].iter().all(|id| id.len() <= 256)
            {
                let is_open = part["time"]["end"].is_null();
                let frame = Frame {
                    session: session.into(),
                    message: message.into(),
                    part: part_id.into(),
                    change: if is_open { Change::Open } else { Change::Close },
                };
                return if is_open && part["text"] == "" {
                    ObservedEvent::Text(frame)
                } else {
                    ObservedEvent::TextAndDirty(frame)
                };
            }
            match session {
                Some(session) => ObservedEvent::DirtySession(session.into()),
                None => ObservedEvent::DirtyAll,
            }
        }
        "message.part.delta" if p["field"] == "text" => {
            if let (Some(session), Some(message), Some(part_id), Some(delta)) = (
                session,
                p["messageID"].as_str(),
                p["partID"].as_str(),
                p["delta"].as_str(),
            ) && [session, message, part_id].iter().all(|id| id.len() <= 256)
            {
                return ObservedEvent::Text(Frame {
                    session: session.into(),
                    message: message.into(),
                    part: part_id.into(),
                    change: Change::Fragment(delta.to_owned()),
                });
            }
            match session {
                Some(session) => ObservedEvent::DirtySession(session.into()),
                None => ObservedEvent::DirtyAll,
            }
        }
        _ => match session {
            Some(session) => ObservedEvent::DirtySession(session.into()),
            None => ObservedEvent::DirtyAll,
        },
    }
}

impl Observer {
    pub(super) fn is_connected(&self) -> bool {
        self.input.is_some()
    }

    pub(super) fn connect(&mut self, runtime: &RouteRuntime, owner: &Owner) {
        if self.input.is_some() || self.retry.is_some_and(|until| until > Instant::now()) {
            return;
        }
        self.retry = Some(Instant::now() + RETRY);
        let Ok(mut stream) = runtime.route_events(owner) else {
            return;
        };
        let (tx, rx) = sync_channel(QUEUE_FRAMES);
        let dirty = Arc::new(Mutex::new(DirtySessions::default()));
        let dirty_writer = Arc::clone(&dirty);
        if thread::Builder::new()
            .name("ox-opencode-sse".into())
            .spawn(move || {
                while let Ok(Some(event)) = stream.read_event() {
                    match classify_event(&event) {
                        ObservedEvent::Ignore => {}
                        ObservedEvent::Text(frame) => {
                            if matches!(&frame.change, Change::Fragment(text) if text.len() > MAX_FRAGMENT_BYTES)
                                || tx.try_send(frame).is_err()
                            {
                                // A skipped fragment makes every later fragment ambiguous.
                                // Drop the feed and let the owner reconcile a fresh snapshot.
                                return;
                            }
                        }
                        ObservedEvent::TextAndDirty(frame) => {
                            let session = frame.session.clone();
                            dirty_writer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .mark_session(session);
                            if tx.try_send(frame).is_err() {
                                return;
                            }
                        }
                        ObservedEvent::DirtySession(session) => {
                            dirty_writer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .mark_session(session);
                        }
                        ObservedEvent::DirtyAll => {
                            dirty_writer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .mark_all();
                        }
                    }
                }
            })
            .is_ok()
        {
            self.input = Some(rx);
            self.dirty = Some(dirty);
        }
    }

    /// Drain active sessions whose state changed on the SSE stream (tool parts,
    /// permission/question asks, session status/idle, or text part close).
    ///
    /// Events belonging to an unknown native session (such as a subagent child
    /// task whose pending permission belongs to a parent turn) mark all active
    /// sessions dirty so subagent asks are reconciled promptly.
    pub(super) fn take_dirty(
        &mut self,
        runtime: &RouteRuntime,
        owner: &Owner,
        active: &HashSet<Uuid>,
    ) -> HashSet<Uuid> {
        let Some(dirty_lock) = &self.dirty else {
            return HashSet::new();
        };
        let (all, sessions) = {
            let mut guard = dirty_lock.lock().unwrap_or_else(|e| e.into_inner());
            let all = std::mem::replace(&mut guard.all, false);
            let sessions = std::mem::take(&mut guard.sessions);
            (all, sessions)
        };
        if all {
            return active.clone();
        }
        let mut out = HashSet::new();
        for native in sessions {
            match runtime.opened_session(owner, &native) {
                Ok(Some(id)) => {
                    if active.contains(&id) {
                        out.insert(id);
                    }
                }
                Ok(None) | Err(_) => {
                    // Unrecognized native session (e.g. a subagent child task)
                    // may carry a pending permission/question for an active turn.
                    return active.clone();
                }
            }
        }
        out
    }

    /// Return true if the feed ended or overflowed. Partial text cannot survive
    /// that boundary because the native feed has no replay cursor.
    pub(super) fn poll(
        &mut self,
        runtime: &RouteRuntime,
        owner: &Owner,
        active: &HashSet<Uuid>,
    ) -> bool {
        if self.input.is_none() {
            return false;
        }
        self.parts.retain(|(id, _), _| active.contains(id));
        for _ in 0..=QUEUE_FRAMES {
            match self.input.as_ref().expect("active event stream").try_recv() {
                Ok(event) => self.observe(event, runtime, owner, active),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.input = None;
                    self.dirty = None;
                    self.parts.clear();
                    return true;
                }
            }
        }
        false
    }

    fn observe(
        &mut self,
        frame: Frame,
        runtime: &RouteRuntime,
        owner: &Owner,
        active: &HashSet<Uuid>,
    ) {
        let Ok(Some(id)) = runtime.opened_session(owner, &frame.session) else {
            return;
        };
        if !active.contains(&id) {
            return;
        }
        let key = (id, frame.part);
        match frame.change {
            Change::Open if self.parts.len() < MAX_OPEN_PARTS => {
                self.parts.entry(key).or_insert(Text {
                    message: frame.message,
                    bytes: 0,
                    unsent: String::new(),
                    requested_refresh: false,
                });
            }
            Change::Open => {}
            Change::Close => {
                self.parts.remove(&key);
            }
            Change::Fragment(fragment) => {
                if let Some(text) = self
                    .parts
                    .get_mut(&key)
                    .filter(|text| text.message == frame.message)
                {
                    if text.bytes.saturating_add(fragment.len()) > MAX_PART_BYTES {
                        self.parts.remove(&key);
                    } else {
                        text.bytes += fragment.len();
                        text.unsent.push_str(&fragment);
                    }
                }
            }
        }
    }

    pub(super) fn unknown_parts(&mut self, known: impl Fn(Uuid, &str) -> bool) -> HashSet<Uuid> {
        self.parts
            .iter_mut()
            .filter_map(|((id, part), text)| {
                if !text.requested_refresh && !text.unsent.is_empty() && !known(*id, part) {
                    text.requested_refresh = true;
                    return Some(*id);
                }
                None
            })
            .collect()
    }

    pub(super) fn flush(
        &mut self,
        known: impl Fn(Uuid, &str) -> bool,
        deliver: impl Fn(Uuid, &str, String),
    ) {
        for ((id, part), text) in &mut self.parts {
            if !text.unsent.is_empty() && known(*id, part) {
                deliver(*id, part, std::mem::take(&mut text.unsent));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(name: &str, properties: serde_json::Value) -> Event {
        Event {
            id: "evt_1".into(),
            name: name.into(),
            properties,
        }
    }

    #[test]
    fn heartbeats_and_text_deltas_do_not_mark_sessions_dirty() {
        assert_eq!(
            classify_event(&event("server.heartbeat", json!({}))),
            ObservedEvent::Ignore
        );
        assert_eq!(
            classify_event(&event("server.connected", json!({}))),
            ObservedEvent::Ignore
        );
        assert_eq!(
            classify_event(&event(
                "message.part.delta",
                json!({
                    "sessionID": "ses_1",
                    "messageID": "msg_1",
                    "partID": "prt_1",
                    "field": "text",
                    "delta": "hello"
                })
            )),
            ObservedEvent::Text(Frame {
                session: "ses_1".into(),
                message: "msg_1".into(),
                part: "prt_1".into(),
                change: Change::Fragment("hello".into()),
            })
        );
    }

    #[test]
    fn text_close_tool_updates_permissions_and_session_idle_mark_dirty() {
        assert!(matches!(
            classify_event(&event(
                "message.part.updated",
                json!({
                    "sessionID": "ses_1",
                    "part": {
                        "id": "prt_1",
                        "messageID": "msg_1",
                        "type": "text",
                        "text": "done",
                        "time": {"end": 123}
                    }
                })
            )),
            ObservedEvent::TextAndDirty(Frame {
                change: Change::Close,
                ..
            })
        ));
        assert!(matches!(
            classify_event(&event(
                "message.part.updated",
                json!({
                    "sessionID": "ses_1",
                    "part": {
                        "id": "prt_1", "messageID": "msg_1",
                        "type": "text", "text": "in progress",
                        "time": {"start": 123}
                    }
                })
            )),
            ObservedEvent::TextAndDirty(Frame {
                change: Change::Open,
                ..
            })
        ));
        assert_eq!(
            classify_event(&event(
                "message.part.updated",
                json!({
                    "sessionID": "ses_1",
                    "part": {"id": "prt_2", "messageID": "msg_1", "type": "tool"}
                })
            )),
            ObservedEvent::DirtySession("ses_1".into())
        );
        assert_eq!(
            classify_event(&event(
                "permission.asked",
                json!({"sessionID": "ses_1", "id": "per_1"})
            )),
            ObservedEvent::DirtySession("ses_1".into())
        );
        assert_eq!(
            classify_event(&event("session.idle", json!({"sessionID": "ses_1"}))),
            ObservedEvent::DirtySession("ses_1".into())
        );
        assert_eq!(
            classify_event(&event("permission.asked", json!({"id": "per_global"}))),
            ObservedEvent::DirtyAll
        );
        assert_eq!(
            classify_event(&event("server.instance.disposed", json!({}))),
            ObservedEvent::DirtyAll
        );
    }
}
