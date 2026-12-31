//! Worker transitions addressed to the hosted session that launched the job.
//! The outbox is part of the ownership ledger. A short stable message lets a
//! restarted host reconcile a send against the parent's native history.
use ox_desk_core::{
    host_protocol::Scope,
    origin::{Origin, Relation},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Notices {
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub observed: BTreeMap<u64, String>,
    #[serde(default)]
    pub pending: Vec<Notice>,
    /// Linked transitions awaiting a durable acknowledgement from their parent host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked: Vec<LinkedNotice>,
    /// The most recent event per parent for Desktop and phone catalog snapshots.
    #[serde(default)]
    pub latest: Vec<Summary>,
    #[serde(default)]
    pub(super) next: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<SessionMessage>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct LinkedNotice {
    pub id: u64,
    pub job: u64,
    pub status: String,
    pub preview: String,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Notice {
    pub id: u64,
    pub scope: Scope,
    pub session: String,
    pub job: u64,
    pub status: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub peer: bool,
    pub submitted: bool,
    pub announced: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub published_to_routines: bool,
    /// Stable routine event identity assigned before forwarding from a
    /// secondary engine so retries and takeover deduplicate identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Last transcript item key present right before `submitted` became `true`
    /// so restart reconciliation only accepts copies added after this point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_after: Option<ox_desk_core::transcript::ItemKey>,
    /// Number of matching user messages already in the transcript before
    /// `submitted` became `true`, preventing an older identical continuation
    /// (such as a previous quota auto-resume) from satisfying a newer notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_matches: Option<usize>,
}

impl Notice {
    pub(crate) fn routine_event_id(&self) -> String {
        self.event_id.clone().unwrap_or_else(|| self.id.to_string())
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Summary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub scope: Scope,
    pub session: String,
    pub job_id: u64,
    pub status: String,
}

pub(crate) type Address = (Scope, String);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionMessage {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<uuid::Uuid>,
    pub sent_at: i64,
    pub from: Option<Address>,
    pub to: Address,
    pub text: String,
}

impl SessionMessage {
    fn display(&self) -> ox_desk_core::session_message::Message {
        fn label((scope, thread): &Address) -> String {
            format!("{} {thread}", scope.route.runtime.name())
        }
        ox_desk_core::session_message::Message {
            from: self.from.as_ref().map_or_else(|| "OX CLI".into(), label),
            to: label(&self.to),
            text: self.text.clone(),
        }
    }

    pub fn prompt(&self) -> String {
        use ox_desk_core::session_message::{GUIDANCE, PREFIX};
        let display = self.display();
        let reply = self.from.as_ref().map_or_else(
            || "from the local CLI".into(),
            |(_, thread)| {
                format!("from {thread}. To reply, use message_ox_session with thread {thread}")
            },
        );
        format!(
            "{PREFIX}{reply} #{id}\n{GUIDANCE}\n\n{body}",
            id = self.id,
            body = serde_json::to_string(&display).expect("message text serializes"),
        )
    }
}

impl Summary {
    pub fn detail(&self) -> serde_json::Value {
        let mut detail = serde_json::json!({"job_id": self.job_id, "status": self.status});
        if let Some(host) = &self.host {
            detail["host"] = host.clone().into();
        }
        detail
    }
}
impl Notices {
    /// A request is a snapshot of an open question, never a result. Once
    /// superseded, even an uncertain submission must not be replayed. The
    /// original approval and native receipt still belong to their owners.
    pub(crate) fn obsolete_requests(&self) -> HashSet<u64> {
        let mut seen = HashSet::new();
        self.pending
            .iter()
            .rev()
            .filter(|n| {
                !n.peer
                    && n.status == "waiting_for_operator"
                    && (!seen.insert(n.job)
                        || self.observed.get(&n.job).is_some_and(|s| s != &n.status))
            })
            .map(|n| n.id)
            .collect()
    }

    /// Take over the outbox of a retired engine that served the same host. Job
    /// numbers are random, so they stay; notice and message numbers are this
    /// outbox's own and are given again. A linked notice waits for its parent
    /// host to acknowledge that number, so an outbox holding one is not taken.
    pub(crate) fn absorb(&mut self, other: Notices) -> Result<(), String> {
        if !other.linked.is_empty() {
            return Err("a linked worker result is waiting for its parent host".into());
        }
        self.initialized |= other.initialized;
        for (job, status) in other.observed {
            self.observed.entry(job).or_insert(status);
        }
        for mut notice in other.pending {
            // A worker notice is one per job and status. Peer messages all carry
            // job 0, and their text, with its message number, tells them apart.
            if self.pending.iter().any(|n| {
                n.job == notice.job
                    && n.session == notice.session
                    && n.status == notice.status
                    && n.peer == notice.peer
                    && (!n.peer
                        || match (&n.event_id, &notice.event_id) {
                            (Some(a), Some(b)) => a == b,
                            _ => n.text == notice.text,
                        })
            }) {
                continue;
            }
            self.next += 1;
            notice.id = self.next;
            self.pending.push(notice);
        }
        for summary in other.latest {
            if !self.latest.iter().any(|s| {
                s.scope == summary.scope
                    && s.session == summary.session
                    && s.job_id == summary.job_id
            }) {
                self.latest.push(summary);
            }
        }
        for mut message in other.messages {
            if self
                .messages
                .iter()
                .any(|m| match (m.transfer, message.transfer) {
                    (Some(a), Some(b)) => a == b,
                    _ => {
                        m.sent_at == message.sent_at
                            && m.from == message.from
                            && m.to == message.to
                            && m.text == message.text
                    }
                })
            {
                continue;
            }
            self.next += 1;
            message.id = self.next;
            self.messages.push(message);
        }
        // Past every number given here, whichever way the next one is taken.
        self.next += 1;
        Ok(())
    }
    pub fn apply_to(&self, state: &mut ox_desk_core::host_protocol::ScopeState) {
        for row in &mut state.sessions {
            let messages = self.outgoing(&state.scope, &row.id);
            if !messages.is_null() {
                row.detail["session_messages"] = messages;
            }
        }
        for summary in self.latest.iter().filter(|s| s.scope == state.scope) {
            if let Some(row) = state.sessions.iter_mut().find(|r| r.id == summary.session) {
                row.detail["worker_notice"] = summary.detail();
            }
        }
    }

    pub fn outgoing(&self, scope: &Scope, id: &str) -> serde_json::Value {
        let messages: Vec<_> = self
            .messages
            .iter()
            .filter(|m| m.from.as_ref().is_some_and(|(s, t)| s == scope && t == id))
            .map(SessionMessage::display)
            .collect();
        if messages.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!(messages)
        }
    }

    pub fn observe(&mut self, origin: &Origin, status: &str, preview: &str) {
        self.observe_on(origin, status, preview, None);
    }
    pub fn observe_on(&mut self, origin: &Origin, status: &str, preview: &str, host: Option<&str>) {
        if origin.relation != Relation::Worker
            || (origin.by_operator && host.is_none())
            || self
                .observed
                .get(&origin.job_id)
                .is_some_and(|s| s == status)
        {
            return;
        }
        if origin.linked.is_some() {
            self.observed.insert(origin.job_id, status.into());
            self.next += 1;
            self.linked.push(LinkedNotice {
                id: self.next,
                job: origin.job_id,
                status: status.into(),
                preview: excerpt(preview),
            });
            return;
        }
        let (Some(scope), Some(session)) = (&origin.parent.scope, &origin.parent.session) else {
            return;
        };
        self.observed.insert(origin.job_id, status.into());
        if status == "running" {
            self.latest
                .retain(|s| s.job_id != origin.job_id || s.status != "waiting_for_operator");
            return;
        }
        self.latest
            .retain(|s| &s.scope != scope || &s.session != session);
        self.latest.push(Summary {
            host: host.map(str::to_owned),
            scope: scope.clone(),
            session: session.clone(),
            job_id: origin.job_id,
            status: status.into(),
        });
        self.next += 1;
        let excerpt = excerpt(preview);
        let mut text = format!(
            "OX worker #{}: {status} (update {}).",
            origin.job_id, self.next
        );
        if !excerpt.is_empty() {
            text.push('\n');
            text.push_str(excerpt.trim_end());
        }
        self.pending.push(Notice {
            id: self.next,
            scope: scope.clone(),
            session: session.clone(),
            job: origin.job_id,
            status: status.into(),
            text,
            peer: false,
            submitted: false,
            announced: false,
            published_to_routines: false,
            event_id: None,
            submitted_after: None,
            baseline_matches: None,
        });
    }
}

pub(crate) fn excerpt(preview: &str) -> String {
    preview
        .trim()
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(480)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(scope: &Scope, id: u64, text: &str) -> Notice {
        Notice {
            id,
            scope: scope.clone(),
            session: "s".into(),
            job: 0,
            status: String::new(),
            text: format!("#{id} {text}"),
            peer: true,
            submitted: false,
            announced: true,
            published_to_routines: false,
            event_id: None,
            submitted_after: None,
            baseline_matches: None,
        }
    }

    #[test]
    fn a_takeover_keeps_every_queued_peer_message_once() {
        let scope = Scope {
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
            project: "/p".into(),
        };
        let mut ours = Notices {
            pending: vec![peer(&scope, 1, "ours")],
            next: 1,
            ..Default::default()
        };
        let theirs = Notices {
            pending: vec![peer(&scope, 1, "first"), peer(&scope, 2, "second")],
            next: 2,
            ..Default::default()
        };
        ours.absorb(theirs.clone()).unwrap();
        ours.absorb(theirs).unwrap();
        let texts: Vec<_> = ours.pending.iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, ["#1 ours", "#1 first", "#2 second"]);
    }
}
