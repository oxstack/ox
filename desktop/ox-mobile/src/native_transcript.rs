//! A bounded reader for message text already loaded in the selected transcript.

use ox_desk_core::transcript::{Row, Transcript, item::Item};

const MAX_MESSAGES: usize = 24;
const MAX_SCANNED_ROWS: usize = MAX_MESSAGES * 8;
const MAX_MESSAGE_BYTES: usize = 4 * 1024;

pub(crate) struct Snapshot {
    pub(crate) messages: Vec<String>,
    pub(crate) limited: bool,
}

pub(crate) fn snapshot(transcript: &Transcript) -> Snapshot {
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
            Item::UserMessage { content } => excerpt(
                "You",
                content.iter().filter_map(|part| part.text.as_deref()),
            ),
            Item::AgentMessage { text, .. } => excerpt("Agent", [text.as_str()]),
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

#[cfg(target_os = "android")]
pub(crate) use android::{Binding, Entry, OpenRequest, openings, set_entry, show};

#[cfg(target_os = "android")]
mod android {
    use super::Snapshot;
    use gpui_mobile::android::jni as bridge;
    use jni::objects::{JObjectArray, JString, JValue};
    use ox_desk_core::host_protocol::Scope;
    use std::sync::{
        LazyLock,
        atomic::{AtomicI64, Ordering},
    };

    const CLASS: &str = "dev.ox.mobile.NativeTranscript";
    static NEXT_TICKET: AtomicI64 = AtomicI64::new(1);

    pub(crate) struct OpenRequest {
        pub(crate) ticket: i64,
        sequence: i64,
    }

    static OPEN: LazyLock<(flume::Sender<OpenRequest>, flume::Receiver<OpenRequest>)> =
        LazyLock::new(|| flume::bounded(1));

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
    }

    impl Entry {
        pub(crate) fn new(binding: Binding<'_>) -> Self {
            Self {
                ticket: NEXT_TICKET.fetch_add(1, Ordering::Relaxed),
                pairing_epoch: binding.pairing_epoch,
                scope: binding.scope.clone(),
                thread: binding.thread.to_owned(),
            }
        }

        pub(crate) fn binding(&self) -> Binding<'_> {
            Binding {
                pairing_epoch: self.pairing_epoch,
                scope: &self.scope,
                thread: &self.thread,
            }
        }
    }

    pub(crate) fn openings() -> flume::Receiver<OpenRequest> {
        OPEN.1.clone()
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

    pub(crate) fn show(request: OpenRequest, snapshot: Snapshot) {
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
                    JValue::Long(request.ticket),
                    JValue::Long(request.sequence),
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
        sequence: i64,
    ) -> jni::sys::jboolean {
        OPEN.0
            .try_send(OpenRequest { ticket, sequence })
            .is_ok()
            .into()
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
                    },
                )]
                .into(),
                detail: Value::Null,
            }],
        })));
        snapshot(store.transcript("open-thread").unwrap())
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
}
