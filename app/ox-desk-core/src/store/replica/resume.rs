//! Resume a scope subscription from the last applied cursor instead of downloading
//! the whole scope again.
//!
//! A closed link keeps what it had to clear for the person (asks, live turn and
//! readiness, row status) in a [`Kept`] beside the cursor it had reached. The next
//! subscription to the same scope sends `Subscribe { after: cursor }` to a host that
//! negotiates `SUBSCRIBE_RESUME_VERSION`. If the host replays, its first frame is a delta and the
//! new connection continues the old replica ([`Store::recover_from`]). If it cannot,
//! it sends a snapshot, which replaces the replica as it always has. Whatever cannot
//! be continued asks again without a cursor and ignores deltas until the snapshot.
use super::*;
use crate::{
    codex::notice::Status,
    host_protocol::{Cursor, Scope},
};

type Resubscribe = Box<dyn Fn() -> io::Result<()> + Send + Sync>;

/// The cursor bookkeeping of one replica connection.
#[derive(Default)]
pub(in crate::store) struct Resume {
    /// The newest host cursor this replica applied.
    pub(super) applied: Option<Cursor>,
    /// Sent with this connection's subscribe; not yet continued from a closed replica.
    after: Option<Cursor>,
    /// Ask this connection's host for a fresh snapshot of the scope.
    resubscribe: Option<Resubscribe>,
    /// A fresh snapshot was requested: earlier deltas apply to nothing here.
    awaiting_snapshot: bool,
    /// The link closed. What it cleared, kept for a resume of exactly `applied`.
    kept: Option<Box<Kept>>,
    /// This replica's link has closed once. A later close (the writer and the reader
    /// both report one) never keeps again: the replica is already cleared.
    closed: bool,
}

pub(in crate::store) struct Kept {
    state: Connection,
    asks: Vec<Ask>,
    rows: Vec<(String, Option<Status>)>,
    threads: Vec<(String, KeptThread)>,
}

pub(in crate::store) struct KeptThread {
    pub(in crate::store) active_turn: Option<String>,
    pub(in crate::store) verified: bool,
    pub(in crate::store) ready: bool,
    pub(in crate::store) loading: bool,
    pub(in crate::store) access: Option<crate::codex::access::Access>,
    pub(in crate::store) ceiling: Option<crate::modes::Level>,
}

impl Store {
    /// Where a new subscription to this replica's scope can resume, once its link has
    /// closed: the scope and the newest cursor it applied.
    pub fn resume_point(&self) -> Option<(Scope, Cursor)> {
        let resume = &self.remote()?.resume;
        resume.kept.as_ref()?;
        Some((
            Scope {
                project: self.profile.project.clone(),
                route: self.profile.route.clone(),
            },
            resume.applied.clone()?,
        ))
    }

    /// Whether a turn was running in `id` when this replica's link closed. The host
    /// goes on without a client, so it may well be running still.
    pub fn was_running(&self, id: &str) -> bool {
        self.remote()
            .and_then(|remote| remote.resume.kept.as_ref())
            .is_some_and(|kept| {
                kept.threads
                    .iter()
                    .any(|(thread, kept)| thread == id && kept.active_turn.is_some())
            })
    }

    /// This connection subscribed with `after`, and `resubscribe` asks the same
    /// connection for a snapshot instead.
    pub(in crate::store) fn set_resume(&mut self, after: Option<Cursor>, resubscribe: Resubscribe) {
        let resume = &mut self.remote_mut().resume;
        resume.after = after;
        resume.resubscribe = Some(resubscribe);
    }

    /// Called as the link closes, before anything is cleared: start keeping it.
    pub(in crate::store) fn keep_for_resume(&mut self) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        // Only the first close keeps: by a second one the first has cleared the
        // replica. A replica that never applied a cursor cannot resume.
        let first = !remote.resume.closed;
        self.remote_mut().resume.closed = true;
        if !first || self.remote().is_some_and(|r| r.resume.applied.is_none()) {
            return false;
        }
        let kept = Kept {
            state: self.state.clone(),
            asks: std::mem::take(&mut self.asks),
            rows: self
                .catalog
                .rows
                .iter_mut()
                .map(|row| (row.id.clone(), row.status.take()))
                .collect(),
            threads: vec![],
        };
        self.remote_mut().resume.kept = Some(Box::new(kept));
        true
    }

    pub(in crate::store) fn keep_thread(&mut self, id: String, thread: KeptThread) {
        if let Some(kept) = self.remote_mut().resume.kept.as_mut() {
            kept.threads.push((id, thread));
        }
    }

    /// Track the host cursor and decide whether a host frame applies to this replica.
    pub(super) fn admit_host_frame(&mut self, frame: &Server) -> io::Result<bool> {
        let (cursor, snapshot) = match frame {
            Server::Snapshot { cursor, .. } => (cursor, true),
            Server::Delta { cursor, .. } => (cursor, false),
            _ => return Ok(true),
        };
        let resume = &mut self.remote_mut().resume;
        if snapshot {
            resume.awaiting_snapshot = false;
            resume.after = None;
        } else if resume.awaiting_snapshot {
            return Ok(false);
        } else if resume.after.is_some() {
            // The host replayed onto a replica that did not continue the closed one.
            return self.request_snapshot().map(|()| false);
        }
        // A frame the closed link still delivered applies to a cleared replica, so
        // it can no longer resume.
        resume.kept = None;
        resume.applied = Some(cursor.clone());
        Ok(true)
    }

    fn request_snapshot(&mut self) -> io::Result<()> {
        let resume = &mut self.remote_mut().resume;
        resume.after = None;
        resume.awaiting_snapshot = true;
        match &resume.resubscribe {
            Some(resubscribe) => resubscribe(),
            None => Err(io::Error::other(
                "This replica cannot ask for a new snapshot",
            )),
        }
    }

    /// This store's connection subscribed with `after`. Continue `previous`, the
    /// closed replica of the same scope, when it stopped at exactly that cursor;
    /// otherwise ask the host for a snapshot. Returns whether it continued.
    pub(in crate::store) fn resume_replica(&mut self, previous: &mut Self) -> bool {
        let Some(after) = self.remote().and_then(|r| r.resume.after.clone()) else {
            return false;
        };
        let continues = self.profile.project == previous.profile.project
            && self.profile.route == previous.profile.route
            && previous
                .resume_point()
                .is_some_and(|(_, cursor)| cursor == after);
        if !continues {
            if let Err(error) = self.request_snapshot() {
                self.notice = Some(error.to_string());
                self.changed.mark(Changed::NOTICE);
            }
            return false;
        }
        std::mem::swap(self, previous);
        // The connection belongs to the new store; the replica to the old one.
        std::mem::swap(
            &mut self.remote_mut().writer,
            &mut previous.remote_mut().writer,
        );
        std::mem::swap(
            &mut self.remote_mut().outbox_writer,
            &mut previous.remote_mut().outbox_writer,
        );
        self.remote_mut().dedupe = previous.remote().unwrap().dedupe;
        std::mem::swap(
            &mut self.remote_mut().resume.resubscribe,
            &mut previous.remote_mut().resume.resubscribe,
        );
        if previous.host_start.is_some() {
            self.host_start = previous.host_start;
        }
        let kept = self
            .remote_mut()
            .resume
            .kept
            .take()
            .expect("a resume point keeps the closed replica");
        let resume = &mut self.remote_mut().resume;
        resume.after = None;
        resume.closed = false;
        // The close queued every selected or busy thread to reopen; a replica
        // continued on a new connection has nothing to reopen.
        self.reopen.clear();
        let Kept {
            state,
            asks,
            rows,
            threads,
        } = *kept;
        self.state = state;
        self.asks = asks;
        let mut statuses: HashMap<_, _> = rows.into_iter().collect();
        for row in &mut self.catalog.rows {
            if let Some(status) = statuses.remove(&row.id) {
                row.status = status;
            }
        }
        for (id, kept) in threads {
            let Some(thread) = self.transcripts.get_mut(&id) else {
                continue;
            };
            thread.active_turn = kept.active_turn;
            thread.verified = kept.verified;
            thread.ready = kept.ready;
            thread.loading = kept.loading;
            thread.access = kept.access;
            thread.ceiling = kept.ceiling;
            self.changed.transcript(&id);
        }
        // Replies to requests sent on the closed connection never arrive on this one.
        let remote = self.remote_mut();
        remote.answering_asks.clear();
        remote.await_new = None;
        remote.stopping = lost_stops(std::mem::take(&mut remote.stopping));
        let options: Vec<_> = remote.unconfirmed_options.drain().map(|(_, t)| t).collect();
        for thread in options {
            self.changed.transcript(&thread);
        }
        // A load this replica asked for may never have reached the host, and the replay
        // carries no answer to it. Clear the local wait and ask again for the open thread.
        let selected = self.selected.clone();
        for (id, thread) in &mut self.transcripts {
            if thread.loading && !thread.is_ready() {
                thread.loading = false;
                self.changed.transcript(id);
            }
        }
        if let Some(id) = selected
            && self.transcripts.get(&id).is_none_or(|t| !t.is_ready())
            && self.catalog_row(&id).is_some()
        {
            match self.forward(Action::SelectThread(id.clone())) {
                Ok(()) => {
                    self.mark_loading(&id);
                    self.changed.transcript(&id);
                }
                Err(error) => self.notice = Some(error.to_string()),
            }
        }
        // Nor do replies to `ReadItems`: ask again for the open thread's items unless
        // they came, and let page requests be made again.
        self.resumed();
        if let Some(drafts) = self.take_replica_drafts() {
            self.restore_replica_drafts(drafts);
        }
        self.changed
            .mark(Changed::CONNECTION | Changed::ASK | Changed::THREADS);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::links::LinkEvent;

    fn replica() -> Store {
        Store::remote_client(
            Profile {
                project: "/p".into(),
                route: Route::CODEX_SUBSCRIPTION,
                provider: String::new(),
            },
            |_, _| Ok("sent".into()),
        )
    }
    fn at(seq: u64) -> Cursor {
        Cursor {
            epoch: "boot".into(),
            seq,
        }
    }
    fn scope() -> Scope {
        Scope {
            project: "/p".into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }
    fn closed() -> LinkEvent {
        LinkEvent::Closed {
            reason: "gone".into(),
            stderr_tail: vec![],
        }
    }

    #[test]
    fn only_a_closed_replica_at_its_last_applied_cursor_is_a_resume_point() {
        let mut store = replica();
        store.apply(closed());
        assert!(store.resume_point().is_none(), "nothing applied yet");

        let mut store = replica();
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: at(3),
            scopes: vec![],
        })));
        store.apply(LinkEvent::Host(Box::new(Server::Delta {
            cursor: at(5),
            scope: scope(),
            changes: vec![],
        })));
        assert!(store.resume_point().is_none(), "still connected");
        store.apply(closed());
        // The writer and the reader both report the close; the first copy stays.
        store.apply(closed());
        assert_eq!(store.resume_point(), Some((scope(), at(5))));
        // A frame the closed link still delivered was applied to a cleared replica.
        store.apply(LinkEvent::Host(Box::new(Server::Delta {
            cursor: at(6),
            scope: scope(),
            changes: vec![],
        })));
        assert!(store.resume_point().is_none());
    }

    /// A replica on a new connection that subscribed with `after`. It counts the
    /// snapshots it asks for.
    fn resuming(after: Cursor) -> (Store, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let mut store = replica();
        store.set_resume(
            Some(after),
            Box::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }),
        );
        (store, asked)
    }
    fn delta(seq: u64) -> LinkEvent {
        LinkEvent::Host(Box::new(Server::Delta {
            cursor: at(seq),
            scope: scope(),
            changes: vec![],
        }))
    }
    fn ready_replica() -> Store {
        let mut store = replica();
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: at(3),
            scopes: vec![ScopeState {
                scope: scope(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: Default::default(),
                detail: serde_json::json!({}),
                synced: Default::default(),
            }],
        })));
        assert_eq!(store.state(), &Connection::Ready);
        store
    }

    #[test]
    fn offline_opening_replays_once_on_the_replacement_transport() {
        use crate::host_protocol::OUTBOX_DEDUPE;
        let mut old = ready_replica();
        old.remote_mut().scope_caps = vec!["start".into(), OUTBOX_DEDUPE.into()];
        old.set_outbox_dedupe(true);
        old.apply(closed());
        assert!(old.can_save_offline(None));
        old.edit(None, "queued while offline".into());
        let record = old.prepare_outbox(None, 99, None).unwrap();
        old.hold_offline(None, None);
        assert_eq!(old.unconfirmed_sends(), std::slice::from_ref(&record));
        let (mut next, _) = resuming(at(3));
        next.set_outbox_dedupe(true);
        let (tx, rx) = std::sync::mpsc::channel();
        next.remote_mut().outbox_writer = Some(Box::new(move |id, action| {
            tx.send((id, action)).unwrap();
            Ok(())
        }));
        next.recover_from(&mut old);
        next.apply(delta(4));
        next.apply(delta(5));
        let (id, action) = rx.try_recv().unwrap();
        assert_eq!(id, record.outbox.unwrap().request);
        assert!(matches!(action, Action::SendText(None, text) if text == "queued while offline"));
        assert!(rx.try_recv().is_err());
        next.apply(LinkEvent::Host(Box::new(Server::Ack { id })));
        assert!(next.unconfirmed_sends().is_empty());
    }

    #[test]
    fn a_close_after_frames_from_a_closed_link_never_restores_a_closed_state() {
        let mut store = ready_replica();
        store.apply(closed());
        store.apply(delta(6));
        store.apply(closed());
        assert!(store.resume_point().is_none());
        let (mut resumed, asked) = resuming(at(6));
        resumed.recover_from(&mut store);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_ne!(resumed.state(), &Connection::Closed("gone".into()));
    }

    #[test]
    fn a_resumed_replica_still_knows_a_stop_the_closed_link_carried() {
        let mut previous = ready_replica();
        previous
            .transcripts
            .entry("t".into())
            .or_default()
            .active_turn = Some("turn-1".into());
        previous.dispatch(Action::Stop("t".into())).unwrap();
        assert_eq!(previous.stop_state("t"), Some(StopState::Sent));
        previous.apply(closed());
        let (mut store, _) = resuming(at(3));
        assert!(store.recover_from(&mut previous));
        assert_eq!(store.stop_state("t"), Some(StopState::Lost));
        // Stopping again follows the new request.
        store.dispatch(Action::Stop("t".into())).unwrap();
        assert_eq!(store.stop_state("t"), Some(StopState::Sent));
    }

    #[test]
    fn a_resume_without_a_previous_replica_asks_for_a_snapshot_and_skips_the_replay() {
        let (mut store, asked) = resuming(at(5));
        store.apply(delta(6));
        store.apply(delta(7));
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(store.remote().unwrap().resume.applied, None);
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: at(8),
            scopes: vec![],
        })));
        store.apply(delta(9));
        assert_eq!(store.remote().unwrap().resume.applied, Some(at(9)));
    }

    #[test]
    fn a_resume_at_another_cursor_asks_for_a_snapshot() {
        let mut previous = ready_replica();
        previous.apply(delta(5));
        previous.apply(closed());
        let (mut store, asked) = resuming(at(4));
        store.recover_from(&mut previous);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
        // The previous replica was not taken.
        assert_eq!(previous.resume_point(), Some((scope(), at(5))));
        store.apply(delta(6));
        assert_eq!(store.remote().unwrap().resume.applied, None);
        // The matching cursor continues it, ready again.
        let (mut store, asked) = resuming(at(5));
        store.recover_from(&mut previous);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(store.state(), &Connection::Ready);
        assert!(store.resume_point().is_none());
        assert!(store.reopen.is_empty());
    }

    #[test]
    fn a_load_the_closed_link_may_have_lost_is_asked_for_again() {
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let profile = || Profile {
            project: "/p".into(),
            route: Route::CODEX_SUBSCRIPTION,
            provider: String::new(),
        };
        let row = crate::store::ThreadRow {
            worker: false,
            parent_thread_id: None,
            agent_nickname: None,
            id: "t".into(),
            cwd: "/p".into(),
            model_provider: "openai".into(),
            model: None,
            name: Some("t".into()),
            preview: String::new(),
            generated_title: None,
            updated_at: 1,
            status: None,
            unread: false,
            activity_order: 0,
        };
        let mut previous = Store::remote_client(profile(), |_, _| Ok("lost".into()));
        previous.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: at(3),
            scopes: vec![ScopeState {
                scope: scope(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![crate::host_protocol::SessionView {
                    id: "t".into(),
                    title: "t".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1,
                    capabilities: vec!["open".into()],
                    detail: serde_json::json!({"row": row, "owned": true}),
                }],
                asks: vec![],
                transcripts: Default::default(),
                detail: serde_json::json!({"provider": "openai"}),
                synced: Default::default(),
            }],
        })));
        previous.dispatch(Action::SelectThread("t".into())).unwrap();
        previous.apply(closed());

        let record = sent.clone();
        let mut store = Store::remote_client(profile(), move |action, _| {
            record.lock().unwrap().push(action);
            Ok("again".into())
        });
        store.set_resume(Some(at(3)), Box::new(|| Ok(())));
        store.recover_from(&mut previous);
        assert!(matches!(
            sent.lock().unwrap().as_slice(),
            [Action::SelectThread(id), Action::ReadItems(read, None)] if id == "t" && read == "t"
        ));
        assert_eq!(store.selected(), Some("t"));
    }
}
