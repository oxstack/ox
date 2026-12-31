//! A bounded reader for message text already loaded in the selected transcript.

use ox_desk_core::{
    handoff,
    origin::Origin,
    session_message::{self, Message},
    transcript::{Row, Transcript, item::Item},
};
#[cfg(any(target_os = "android", test))]
use std::collections::VecDeque;

const MAX_MESSAGES: usize = 24;
const MAX_OUTGOING: usize = 6;
const MAX_SCANNED_ROWS: usize = MAX_MESSAGES * 8;
const MAX_MESSAGE_BYTES: usize = 4 * 1024;

pub(crate) struct Snapshot {
    pub(crate) messages: Vec<String>,
    pub(crate) limited: bool,
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn has_draft_input(text: &str, attachments: usize) -> bool {
    !text.trim().is_empty() || attachments != 0
}

/// `origin` tells a continued thread apart, whose first message carries the
/// earlier conversation. The reader folds that part as the screen does.
pub(crate) fn snapshot(
    transcript: &Transcript,
    sent: Vec<Message>,
    origin: Option<&Origin>,
) -> Snapshot {
    let first = transcript.len().saturating_sub(MAX_SCANNED_ROWS);
    let mut limited = first > 0 || transcript.has_older();
    let mut messages = Vec::new();
    for index in (first..transcript.len()).rev() {
        let Some(Row::Message(key)) = transcript.row(index) else {
            continue;
        };
        let Some(entry) = transcript.entry(key) else {
            continue;
        };
        let message = match &entry.item {
            Item::UserMessage { content, source } => {
                let mut parts = content.iter().filter_map(|part| part.text.as_deref());
                match parts
                    .next()
                    .and_then(|text| session_message::relay(*source, text))
                {
                    Some(message) => excerpt(&message.from_label(), [message.text.as_str()]),
                    None => {
                        let text = content
                            .iter()
                            .filter_map(|part| part.text.as_deref())
                            .collect::<Vec<_>>()
                            .join("\n");
                        match handoff::fold(origin, transcript, key, &text) {
                            Some((_, request)) => excerpt("You", [request]),
                            None => excerpt("You", [text.as_str()]),
                        }
                    }
                }
            }
            Item::AgentMessage { text, is_update } => excerpt(
                if *is_update { "Progress" } else { "Agent" },
                [text.as_str()],
            ),
            Item::Reasoning { summary } => {
                excerpt("Reasoning summary", summary.iter().map(String::as_str))
            }
            _ => None,
        };
        if let Some((message, clipped)) = message {
            if messages.len() == MAX_MESSAGES {
                limited = true;
                break;
            }
            limited |= clipped;
            messages.push(message);
        }
    }
    messages.reverse();
    limited |= sent.len() > MAX_OUTGOING;
    for message in sent.iter().skip(sent.len().saturating_sub(MAX_OUTGOING)) {
        if let Some((text, clipped)) = excerpt(&message.to_label(), [message.text.as_str()]) {
            messages.push(text);
            limited |= clipped;
        }
    }
    Snapshot { messages, limited }
}

fn excerpt<'a>(role: &str, parts: impl IntoIterator<Item = &'a str>) -> Option<(String, bool)> {
    let mut text = String::new();
    for part in parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        if !text.is_empty() {
            if text.len() == MAX_MESSAGE_BYTES {
                return Some((format!("{role}\n{text}…"), true));
            }
            text.push('\n');
        }
        let available = MAX_MESSAGE_BYTES - text.len();
        if part.len() > available {
            text.push_str(&part[..part.floor_char_boundary(available)]);
            return Some((format!("{role}\n{}…", text.trim_end()), true));
        }
        text.push_str(part);
    }
    (!text.is_empty()).then(|| (format!("{role}\n{text}"), false))
}

#[cfg(any(target_os = "android", test))]
#[derive(Default)]
struct PanelClock {
    request: i64,
    revision: i64,
    open: bool,
}

#[cfg(any(target_os = "android", test))]
impl PanelClock {
    fn begin(&mut self, request: i64) -> bool {
        if self.open || request <= self.request {
            return false;
        }
        *self = Self {
            request,
            revision: 0,
            open: true,
        };
        true
    }

    fn accept(&mut self, request: i64, revision: i64) -> bool {
        if !self.open || request != self.request || revision <= self.revision {
            return false;
        }
        self.revision = revision;
        true
    }

    fn close(&mut self) {
        self.open = false;
    }
}

#[cfg(any(target_os = "android", test))]
pub(crate) struct Event {
    pub(crate) ticket: i64,
    pub(crate) request: i64,
    pub(crate) revision: i64,
    pub(crate) kind: EventKind,
}

#[cfg(any(target_os = "android", test))]
pub(crate) enum EventKind {
    Open,
    Edit(String),
    Send(String),
    Close,
}

/// Preserve text typed before the active entry was cleared. A queued Send
/// preserves its text as a draft, so leaving never dispatches a host action.
#[cfg(any(target_os = "android", test))]
fn pending_draft(
    events: &mut VecDeque<Event>,
    ticket: i64,
    clock: &mut PanelClock,
) -> Option<String> {
    let mut remaining = VecDeque::new();
    let mut last_edit = None;
    for event in events.drain(..) {
        if event.ticket != ticket {
            remaining.push_back(event);
        } else if clock.accept(event.request, event.revision) {
            match event.kind {
                EventKind::Edit(text) | EventKind::Send(text) => last_edit = Some(text),
                EventKind::Close => clock.close(),
                EventKind::Open => {}
            }
        }
    }
    *events = remaining;
    last_edit
}

#[cfg(target_os = "android")]
pub(crate) use android::{
    Binding, Entry, Presentation, discard, events, next_event, set_entry, show,
};

#[cfg(target_os = "android")]
mod android {
    use super::{Event, EventKind, PanelClock, Snapshot, pending_draft};
    use gpui_mobile::android::jni as bridge;
    use jni::objects::{JObjectArray, JString, JValue};
    use ox_desk_core::host_protocol::Scope;
    use std::collections::VecDeque;
    use std::sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    };

    const CLASS: &str = "dev.ox.mobile.NativeTranscript";
    static NEXT_TICKET: AtomicI64 = AtomicI64::new(1);

    static WAKE: LazyLock<(flume::Sender<()>, flume::Receiver<()>)> =
        LazyLock::new(|| flume::bounded(1));
    static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

    fn enqueue(event: Event) {
        let mut events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(event.kind, EventKind::Edit(_))
            && let Some(previous) = events.back_mut()
            && matches!(previous.kind, EventKind::Edit(_))
            && previous.ticket == event.ticket
            && previous.request == event.request
            && previous.revision < event.revision
        {
            *previous = event;
        } else {
            events.push_back(event);
        }
        let _ = WAKE.0.try_send(());
    }

    pub(crate) fn events() -> flume::Receiver<()> {
        WAKE.1.clone()
    }

    pub(crate) fn next_event() -> Option<Event> {
        EVENTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    /// Remove work that no longer owns a panel. Apply the latest typed text
    /// before parking the current conversation, without sending as it leaves.
    pub(crate) fn discard(entry: &mut Entry) -> Option<String> {
        let mut events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
        pending_draft(&mut events, entry.ticket, &mut entry.clock)
    }

    #[derive(PartialEq, Eq)]
    pub(crate) struct Presentation {
        pub(crate) draft: String,
        pub(crate) notice: String,
        pub(crate) attachments: i32,
        pub(crate) can_send: bool,
        pub(crate) waiting: bool,
        pub(crate) running: bool,
    }

    #[derive(Eq, PartialEq)]
    pub(crate) struct Binding<'a> {
        pub(crate) pairing_epoch: u64,
        pub(crate) scope: &'a Scope,
        pub(crate) thread: &'a str,
    }

    pub(crate) struct Entry {
        pub(crate) ticket: i64,
        pairing_epoch: u64,
        scope: Scope,
        thread: String,
        clock: PanelClock,
        presented: Option<(i64, Presentation)>,
    }

    impl Entry {
        pub(crate) fn new(binding: Binding<'_>) -> Self {
            Self {
                ticket: NEXT_TICKET.fetch_add(1, Ordering::Relaxed),
                pairing_epoch: binding.pairing_epoch,
                scope: binding.scope.clone(),
                thread: binding.thread.to_owned(),
                clock: PanelClock::default(),
                presented: None,
            }
        }

        pub(crate) fn binding(&self) -> Binding<'_> {
            Binding {
                pairing_epoch: self.pairing_epoch,
                scope: &self.scope,
                thread: &self.thread,
            }
        }

        pub(crate) fn open(&mut self, request: i64) -> bool {
            if !self.clock.begin(request) {
                return false;
            }
            self.presented = None;
            true
        }

        pub(crate) fn is_open(&self) -> bool {
            self.clock.open
        }

        pub(crate) fn accept(&mut self, event: &Event) -> bool {
            event.ticket == self.ticket && self.clock.accept(event.request, event.revision)
        }

        pub(crate) fn close(&mut self) {
            self.clock.close();
            self.presented = None;
        }

        pub(crate) fn present(&mut self, view: Presentation) {
            let revision = self.clock.revision;
            if self
                .presented
                .as_ref()
                .is_some_and(|(seen, previous)| *seen == revision && *previous == view)
            {
                return;
            }
            present(self.ticket, self.clock.request, revision, &view);
            self.presented = Some((revision, view));
        }
    }

    pub(crate) fn set_entry(ticket: i64) {
        let _ = bridge::with_env(|env| {
            let activity = bridge::activity(env)?;
            let class = bridge::find_app_class(env, CLASS)?;
            env.call_static_method(
                &class,
                jni::jni_str!("setEntry"),
                jni::jni_sig!("(Landroid/app/Activity;J)V"),
                &[JValue::Object(&activity), JValue::Long(ticket)],
            )
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
    }

    pub(crate) fn show(ticket: i64, request: i64, snapshot: Snapshot) {
        let _ = bridge::with_env(|env| {
            let activity = bridge::activity(env)?;
            let class = bridge::find_app_class(env, CLASS)?;
            let messages =
                JObjectArray::<JString>::new(env, snapshot.messages.len(), &JString::null())
                    .map_err(|error| error.to_string())?;
            for (index, message) in snapshot.messages.iter().enumerate() {
                let message = env.new_string(message).map_err(|error| error.to_string())?;
                messages
                    .set_element(env, index, &message)
                    .map_err(|error| error.to_string())?;
            }
            env.call_static_method(
                &class,
                jni::jni_str!("show"),
                jni::jni_sig!("(Landroid/app/Activity;JJ[Ljava/lang/String;Z)V"),
                &[
                    JValue::Object(&activity),
                    JValue::Long(ticket),
                    JValue::Long(request),
                    JValue::Object(messages.as_ref()),
                    JValue::Bool(snapshot.limited),
                ],
            )
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_dev_ox_mobile_NativeTranscript_nativeOpen(
        _env: *mut jni::sys::JNIEnv,
        _class: jni::sys::jclass,
        ticket: i64,
        request: i64,
    ) {
        enqueue(Event {
            ticket,
            request,
            revision: 0,
            kind: EventKind::Open,
        });
    }

    #[unsafe(no_mangle)]
    unsafe extern "system" fn Java_dev_ox_mobile_NativeTranscript_nativeEvent(
        _env: *mut jni::sys::JNIEnv,
        _class: jni::sys::jclass,
        ticket: i64,
        request: i64,
        revision: i64,
        kind: i32,
        text: jni::sys::jstring,
    ) {
        let kind = match kind {
            0 | 1 if !text.is_null() => {
                let Ok(value) = bridge::with_env(|env| {
                    // Java owns the non-null string for this callback.
                    let value = unsafe { JString::from_raw(env, text) };
                    value.try_to_string(env).map_err(|error| error.to_string())
                }) else {
                    return;
                };
                if kind == 0 {
                    EventKind::Edit(value)
                } else {
                    EventKind::Send(value)
                }
            }
            2 => EventKind::Close,
            _ => return,
        };
        enqueue(Event {
            ticket,
            request,
            revision,
            kind,
        });
    }

    fn present(ticket: i64, request: i64, revision: i64, view: &Presentation) {
        let _ = bridge::with_env(|env| {
            let activity = bridge::activity(env)?;
            let class = bridge::find_app_class(env, CLASS)?;
            let draft = env
                .new_string(&view.draft)
                .map_err(|error| error.to_string())?;
            let notice = env
                .new_string(&view.notice)
                .map_err(|error| error.to_string())?;
            env.call_static_method(
                &class,
                jni::jni_str!("present"),
                jni::jni_sig!(
                    "(Landroid/app/Activity;JJJLjava/lang/String;Ljava/lang/String;IZZZ)V"
                ),
                &[
                    JValue::Object(&activity),
                    JValue::Long(ticket),
                    JValue::Long(request),
                    JValue::Long(revision),
                    JValue::Object(&draft),
                    JValue::Object(&notice),
                    JValue::Int(view.attachments),
                    JValue::Bool(view.can_send),
                    JValue::Bool(view.waiting),
                    JValue::Bool(view.running),
                ],
            )
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::{Cursor, Scope, ScopeState, Server, Timeline, TimelineItem},
        links::LinkEvent,
        runtime::Route,
        store::{Profile, Store},
    };
    use serde_json::{Value, json};

    fn snapshot_from(items: Vec<TimelineItem>) -> Snapshot {
        snapshot_with_outgoing(items, vec![])
    }

    fn snapshot_with_outgoing(items: Vec<TimelineItem>, sent: Vec<Message>) -> Snapshot {
        snapshot_continued(items, sent, None)
    }

    fn snapshot_continued(
        items: Vec<TimelineItem>,
        sent: Vec<Message>,
        origin: Option<&Origin>,
    ) -> Snapshot {
        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| panic!("reading a transcript must not send a host action"),
        );
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope,
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: [(
                    "open-thread".into(),
                    Timeline {
                        items,
                        detail: Value::Null,
                        ..Default::default()
                    },
                )]
                .into(),
                detail: Value::Null,
                synced: Default::default(),
            }],
        })));
        snapshot(store.transcript("open-thread").unwrap(), sent, origin)
    }

    fn item(id: &str, role: &str, text: &str, detail: Value) -> TimelineItem {
        TimelineItem {
            id: id.into(),
            role: role.into(),
            text: text.into(),
            turn: "turn".into(),
            revision: 1,
            detail,
        }
    }

    #[test]
    fn reader_distinguishes_a_legacy_notice_from_a_person_quoting_it() {
        let text = "OX worker #42: failed (update 9).\nDisconnected";
        let shown = snapshot_from(vec![
            item(
                "notice",
                "user",
                text,
                json!({"UserMessage":{"content":[{"text":text}]}}),
            ),
            item(
                "person",
                "user",
                text,
                json!({"UserMessage":{"source":"person","content":[{"text":text}]}}),
            ),
        ]);
        assert_eq!(
            shown.messages,
            [
                "From Worker #42 · Update 9 · FAILED\nDisconnected".to_owned(),
                format!("You\n{text}")
            ]
        );
    }

    #[test]
    fn only_message_text_keeps_thread_order_and_speaks_the_role() {
        let shown = snapshot_from(vec![
            item(
                "first",
                "user",
                "First",
                json!({"UserMessage": {"content": [
                    {"text":"First"},
                    {"path":"/private/attachment.jpg"},
                    {"text":"Second"}
                ]}}),
            ),
            item(
                "tools",
                "tool",
                "Private command",
                json!({"item": {"ToolCall": {"status": "complete", "tool": "Private command"}}}),
            ),
            item("last", "assistant", "Latest answer", Value::Null),
        ]);
        assert_eq!(
            shown.messages,
            ["You\nFirst\nSecond", "Agent\nLatest answer"]
        );
        assert!(!shown.limited);
    }

    #[test]
    fn a_continued_thread_reads_the_request_without_the_carried_history() {
        let scope = json!({"project": "/fixture", "route": Route::CODEX_SUBSCRIPTION});
        let origin: Origin = serde_json::from_value(json!({
            "relation": "handoff",
            "parent": {"project": "/fixture", "scope": null, "session": "s", "runtime": "claude"},
            "launch": "operator:x", "by_operator": true, "runtime": "codex",
            "route": Route::CODEX_SUBSCRIPTION, "mode": "session", "job_id": 0,
            "requested": "read", "ceiling": "read", "source": null,
            "handoff": {
                "scope": scope, "session": "s", "native": null, "title": "Earlier",
                "runtime": "claude", "route": Route::CODEX_SUBSCRIPTION,
                "source_access": null, "source_level": null, "decision": "inherited",
                "selection": {
                    "total": 1, "carried": 1, "omitted": 0, "items": [], "cut": [],
                    "ranges": [], "window": 0, "window_known": false
                }
            }
        }))
        .unwrap();
        let first = "<ox-handoff>\ncarried history\n</ox-handoff>\n\nFinish the job";
        let content = json!({"UserMessage": {"content": [{"text": first}]}});
        let items = || vec![item("first", "user", first, content.clone())];
        let shown = snapshot_continued(items(), vec![], Some(&origin));
        assert_eq!(shown.messages, ["You\nFinish the job"]);
        // Without the host's handoff record the text is the person's own.
        assert_eq!(snapshot_from(items()).messages, [format!("You\n{first}")]);
    }

    #[test]
    fn outgoing_peer_messages_leave_room_for_recent_conversation() {
        let sent = (0..MAX_MESSAGES + 1)
            .map(|index| Message {
                from: "codex sender".into(),
                to: "claude recipient".into(),
                text: format!("Message {index}"),
            })
            .collect();
        let shown = snapshot_with_outgoing(
            vec![item("last", "assistant", "Latest answer", Value::Null)],
            sent,
        );
        assert_eq!(shown.messages.len(), 1 + MAX_OUTGOING);
        assert_eq!(shown.messages[0], "Agent\nLatest answer");
        assert!(
            shown
                .messages
                .last()
                .unwrap()
                .ends_with(&format!("Message {MAX_MESSAGES}"))
        );
        assert!(shown.limited);
    }

    #[test]
    fn long_conversations_keep_the_most_recent_rows_and_flag_excerpts() {
        let shown = snapshot_from(
            (0..MAX_MESSAGES + 2)
                .map(|index| {
                    item(
                        &index.to_string(),
                        "assistant",
                        &format!("Message {index}"),
                        Value::Null,
                    )
                })
                .collect(),
        );
        assert_eq!(shown.messages.len(), MAX_MESSAGES);
        assert_eq!(shown.messages.first().unwrap(), "Agent\nMessage 2");
        assert_eq!(
            shown.messages.last().unwrap(),
            &format!("Agent\nMessage {}", MAX_MESSAGES + 1)
        );
        assert!(shown.limited);
    }

    #[test]
    fn long_text_ends_on_a_unicode_boundary() {
        let text = format!("{}é", "x".repeat(MAX_MESSAGE_BYTES - 1));
        let (shown, clipped) = excerpt("Agent", [text.as_str()]).unwrap();
        assert_eq!(
            shown,
            format!("Agent\n{}…", "x".repeat(MAX_MESSAGE_BYTES - 1))
        );
        assert!(clipped);
        assert!(excerpt("You", ["", "  "]).is_none());
    }

    #[test]
    fn panel_events_are_accepted_once_and_only_by_the_request_that_opened() {
        let mut panel = PanelClock::default();
        assert!(!panel.accept(1, 1));
        assert!(panel.begin(1));
        assert!(panel.accept(1, 2));
        assert!(!panel.accept(1, 1));
        assert!(!panel.accept(1, 2));
        assert!(!panel.accept(2, 3));
        assert!(!panel.begin(2));
        assert!(panel.accept(1, 3));
        panel.close();
        assert!(!panel.accept(1, 4));
        assert!(!panel.begin(1));
        assert!(panel.begin(2));
        assert!(!panel.accept(1, 5));
        assert!(panel.accept(2, 1));
    }

    #[test]
    fn a_draft_can_contain_text_photos_or_both() {
        assert!(has_draft_input("A prompt", 0));
        assert!(has_draft_input(" \n", 1));
        assert!(has_draft_input("Describe these", 2));
        assert!(!has_draft_input(" \n", 0));
    }

    #[test]
    fn leaving_keeps_the_latest_queued_draft_for_that_open_panel() {
        let mut panel = PanelClock::default();
        assert!(panel.begin(3));
        let event = |ticket, request, revision, kind| Event {
            ticket,
            request,
            revision,
            kind,
        };
        let mut queued = VecDeque::from([
            event(7, 2, 2, EventKind::Edit("stale panel".into())),
            event(7, 3, 1, EventKind::Edit("previous draft".into())),
            event(8, 4, 0, EventKind::Open),
            event(7, 3, 2, EventKind::Send("last typed draft".into())),
            event(7, 3, 3, EventKind::Close),
            event(7, 3, 4, EventKind::Edit("late callback".into())),
        ]);
        assert_eq!(
            pending_draft(&mut queued, 7, &mut panel).as_deref(),
            Some("last typed draft")
        );
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].ticket, 8);
    }
}
