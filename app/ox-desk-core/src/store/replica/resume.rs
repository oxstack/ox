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
    applied: Option<Cursor>,
    /// Sent with this connection's subscribe; not yet continued from a closed replica.
    after: Option<Cursor>,
    /// Ask this connection's host for a fresh snapshot of the scope.
    resubscribe: Option<Resubscribe>,
    /// A fresh snapshot was requested: earlier deltas apply to nothing here.
    awaiting_snapshot: bool,
    /// The link closed. What it cleared, kept for a resume of exactly `applied`.
    kept: Option<Box<Kept>>,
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

    /// This connection subscribed with `after`, and `resubscribe` asks the same
    /// connection for a snapshot instead.
    pub(super) fn set_resume(&mut self, after: Option<Cursor>, resubscribe: Resubscribe) {
        let resume = &mut self.remote_mut().resume;
        resume.after = after;
        resume.resubscribe = Some(resubscribe);
    }

    /// Called as the link closes, before anything is cleared: start keeping it.
    pub(in crate::store) fn keep_for_resume(&mut self) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        // A second close of the same link (writer and reader both report) keeps
        // the first copy; a replica that never applied a cursor cannot resume.
        if remote.resume.kept.is_some() || remote.resume.applied.is_none() {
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
        // A frame the closed link still delivered moves the replica past its kept copy.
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
        self.remote_mut().resume.after = None;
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
        let options: Vec<_> = remote.unconfirmed_options.drain().map(|(_, t)| t).collect();
        for thread in options {
            self.changed.transcript(&thread);
        }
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
}
