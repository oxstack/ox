use super::*;
use crate::worker_notices::{Address, Notice, SessionMessage};

const MAX_TEXT: usize = 8 * 1024;
const RECENT: usize = 256;
const PENDING_PER_HOST: usize = 256;
const PER_PAIR: usize = 4;
const PER_MINUTE: usize = 64;
const PENDING_PER_SESSION: usize = 8;
const UNLIMITED_RATE_ENV: &str = "OX_ALLOW_UNLIMITED_SESSION_MESSAGE_RATE";
const UNLIMITED_QUEUE_ENV: &str = "OX_ALLOW_UNLIMITED_SESSION_MESSAGE_QUEUE";
const MAX_BYTES_ENV: &str = "OX_SESSION_MESSAGE_MAX_BYTES";

fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

impl Engine {
    fn messageable_sessions(&self) -> impl Iterator<Item = (&Scope, &Live, String)> {
        self.running.iter().flat_map(move |(scope, live)| {
            let local_runtime = matches!(scope.route.runtime, Runtime::Codex | Runtime::Claude);
            live.store
                .live_threads()
                .into_iter()
                .filter(move |id| {
                    local_runtime
                        && live.store.state() == &Connection::Ready
                        && !live.store.is_draft(id)
                        && !live.store.is_ended(id)
                        && !live.store.move_writer_is_unpublished(id)
                        && self.source_moves.ledger.can_start_turn(scope, id)
                })
                .map(move |id| (scope, live, id))
        })
    }

    pub(super) fn list_peer_sessions(&self, sender: &Address) -> Value {
        let mut sessions: Vec<_> = self
            .messageable_sessions()
            .filter(|(scope, _, id)| *scope != &sender.0 || id != &sender.1)
            .map(|(scope, live, id)| {
                let model = self
                    .workers
                    .get(scope, &id)
                    .and_then(|entry| {
                        crate::workers::model_report(entry)["actual_model"]
                            .as_str()
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| live.store.options(Some(&id)).model);
                json!({
                    "thread": id,
                    "runtime": scope.route.runtime,
                    "model": (!model.is_empty()).then_some(model),
                    "project": scope.project,
                    "title": live.store.catalog_row(&id).map(|row| row.title()),
                    "busy": live.store.thread_busy(&id),
                })
            })
            .collect();
        sessions.sort_by(|a, b| a["thread"].as_str().cmp(&b["thread"].as_str()));
        json!({"sessions": sessions})
    }

    pub(super) fn message_session(
        &mut self,
        from: Option<Address>,
        prefix: &str,
        text: String,
    ) -> Result<Value, String> {
        if self.draining.is_some() || self.update_reserved() {
            return Err(crate::handover::REFUSAL.into());
        }
        let max_text = std::env::var(MAX_BYTES_ENV)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&limit| limit > 0)
            .unwrap_or(MAX_TEXT);
        if text.trim().is_empty() || text.len() > max_text {
            return Err(format!(
                "Send nonempty message text of at most {max_text} bytes. The host owner can set {MAX_BYTES_ENV}."
            ));
        }
        if prefix.is_empty() || prefix.len() > 256 {
            return Err("Provide a thread ID or a unique prefix.".into());
        }
        let mut candidates: Vec<_> = self
            .messageable_sessions()
            .filter(|(_, _, id)| id.starts_with(prefix))
            .map(|(scope, _, id)| (scope.clone(), id))
            .collect();
        if candidates.iter().any(|(_, id)| id == prefix) {
            candidates.retain(|(_, id)| id == prefix);
        }
        let to = match candidates.as_slice() {
            [] => return Err(format!("No live session matches {prefix:?}.")),
            [to] if Some(to) == from.as_ref() => {
                return Err("Choose another live session.".into());
            }
            [to] => to.clone(),
            _ => return Err(format!("{prefix:?} is ambiguous. Use a longer thread ID.")),
        };
        let outbox = &self.ledger.data.worker_notices;
        let now = crate::durable::unix_now();
        let recent = outbox
            .messages
            .iter()
            .filter(|m| now.saturating_sub(m.sent_at) < 60);
        // Automatically woken peers can start paid turns repeatedly. Successful
        // calls have already incurred their provider charges when the user stops
        // a loop. The host owner may explicitly allow an unlimited send rate.
        if !enabled(UNLIMITED_RATE_ENV)
            && (recent.clone().count() >= PER_MINUTE
                || recent
                    .filter(|m| {
                        (m.from == from && m.to == to)
                            || (m.from.as_ref() == Some(&to) && from.as_ref() == Some(&m.to))
                    })
                    .count()
                    >= PER_PAIR)
        {
            return Err(format!(
                "The session message rate limit was reached. Try again in a minute. The host owner can set {UNLIMITED_RATE_ENV}=1 to disable the rate limit."
            ));
        }
        // Bound the disk space of undelivered messages so a backlog cannot
        // fill it and prevent the host from saving changes needed for recovery.
        if !enabled(UNLIMITED_QUEUE_ENV)
            && (outbox.pending.iter().filter(|n| n.peer).count() >= PENDING_PER_HOST
                || outbox
                    .pending
                    .iter()
                    .filter(|n| n.peer && n.scope == to.0 && n.session == to.1)
                    .count()
                    >= PENDING_PER_SESSION)
        {
            return Err(format!(
                "The session message queue is full. Try again after delivery. The host owner can set {UNLIMITED_QUEUE_ENV}=1."
            ));
        }
        let id = outbox.next + 1;
        let message = SessionMessage {
            id,
            sent_at: now,
            from: from.clone(),
            to: to.clone(),
            text,
        };
        let prompt = message.prompt();
        self.ledger
            .change(|data| {
                let outbox = &mut data.worker_notices;
                outbox.next = id;
                outbox.pending.push(Notice {
                    id,
                    scope: to.0.clone(),
                    session: to.1.clone(),
                    text: prompt,
                    job: 0,
                    status: String::new(),
                    peer: true,
                    submitted: false,
                    announced: true,
                    published_to_routines: false,
                });
                outbox.messages.push(message);
                let excess = outbox.messages.len().saturating_sub(RECENT);
                outbox.messages.drain(..excess);
            })
            .map_err(|e| e.to_string())?;
        if let Some((scope, _)) = from.as_ref().filter(|(scope, _)| *scope != to.0) {
            self.process_scope(scope, vec![], true)
                .map_err(|e| e.to_string())?;
        }
        self.process_scope(&to.0, vec![], true)
            .map_err(|e| e.to_string())?;
        self.deliver_worker_notices().map_err(|e| e.to_string())?;
        Ok(json!({"thread": to.1, "message_id": id, "accepted": true}))
    }
}
