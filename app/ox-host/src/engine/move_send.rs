//! Source-side validation at the boundary of the connected destination host.
use super::{Change, Engine, Message, Scope, Server, target_moves::TargetMoves};
pub(crate) use crate::move_ledger::PortableNegotiation;
use crate::{
    move_bundle::{Bundle, MoveSidecarExtras, Presentation},
    move_ledger::{
        Activated, ArchivePin, Cancelled, Commit, Ledger, Plan, Prepared, Proposal, Status,
    },
};
use ox_desk_core::{
    actions::{Action, MoveSession},
    host_protocol::{SessionView, Timeline},
    mentions::ComposerContext,
    store::Connection,
};
use ox_host_service::checkout::project_location;
use ox_host_web::{
    move_manifest::{Manifest, PORTABLE_MOVE_CAPABILITY, PORTABLE_MOVE_MEMORY_CAPABILITY},
    move_transport::{Cancellation, Offer, Reservation, Sender},
    paired_hosts::SavedHost,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Outgoing {
    reserving: HashMap<Uuid, Request>,
    transferring: HashSet<Uuid>,
    reopening: HashMap<Uuid, u64>,
    cancellations: HashMap<Uuid, CancellationDelivery>,
    pub(super) errors: HashMap<Uuid, String>,
    /// Committed moves whose destination could not be reached: how many
    /// times each was tried, and when it is tried again.
    activations: HashMap<Uuid, (u32, Instant)>,
}

/// How long to wait before telling the destination again that a move is
/// committed, after that many failures to reach it.
pub(super) fn activation_wait(failures: u32) -> Duration {
    Duration::from_secs(match failures {
        0 | 1 => 2,
        2 => 5,
        3 => 15,
        _ => 30,
    })
}

/// The destination was not reached, as opposed to reached and refusing.
fn unreached(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotConnected | io::ErrorKind::TimedOut
    )
}

enum CancellationDelivery {
    Sending,
    RetryAfter(Instant),
}

struct Request {
    client: u64,
    key: String,
    scope: Scope,
    thread: String,
    turn: Option<String>,
}

pub(crate) enum Outcome {
    Reserved(Uuid, io::Result<(Plan, PortableNegotiation)>),
    Prepared(Plan, io::Result<(ArchivePin, Prepared, bool)>),
    Activated(Plan, io::Result<Activated>),
    Cancelled(Cancelled, io::Result<()>),
}

impl Outgoing {
    /// When the next committed move is told to its destination again.
    pub(super) fn activation_deadline(&self) -> Option<Instant> {
        self.activations
            .iter()
            .filter(|(id, _)| !self.transferring.contains(id))
            .map(|(_, (_, at))| *at)
            .min()
    }

    pub(super) fn project_row(
        &self,
        ledger: &Ledger,
        links: &Path,
        targets: &TargetMoves,
        scope: &Scope,
        row: &mut SessionView,
    ) -> io::Result<()> {
        if !scope.route.runtime.supports_session_moves() {
            return Ok(());
        }
        targets.stamp_row(scope, row);
        if let Some(progress) = self.progress(ledger, links, scope, &row.id)? {
            attach_move_progress(row, progress);
        } else if is_owned_lead(row)
            && row.detail["native_live"].is_null()
            && row.detail["terminal"] != true
            && (scope.route.runtime != ox_desk_core::runtime::Runtime::Claude
                || row
                    .capabilities
                    .iter()
                    .any(|capability| capability == "end"))
            && row
                .capabilities
                .iter()
                .any(|capability| capability == "open")
        {
            row.capabilities.push("move_session".into());
        }
        Ok(())
    }

    fn progress(
        &self,
        ledger: &Ledger,
        links: &Path,
        scope: &Scope,
        native: &str,
    ) -> io::Result<Option<Value>> {
        let Some((plan, status, stage)) = ledger.source_move_at(scope, native)? else {
            return Ok(None);
        };
        let error = self.errors.get(&plan.id);
        let phase = match status {
            Status::Queued if error.is_some() => "failed",
            Status::Queued if ledger.queued_result_seen(&plan)? => "waiting_for_workers",
            Status::Queued => "waiting",
            Status::Preparing if error.is_some() => "failed",
            Status::Preparing => "preparing",
            Status::Fenced if error.is_none() => "closing",
            Status::Fenced | Status::Released | Status::Committed => "checking",
            Status::Confirmed => "ready",
            Status::Cancelled => "cancelled",
            Status::Prepared | Status::Active => return Ok(None),
        };
        let destination = linked_host(links, plan.target_host).ok();
        let name = destination
            .as_ref()
            .map_or("Connected host", |host| host.name.as_str());
        let origin = destination.as_ref().map(|host| host.origin.as_str());
        let portable_transferred = ledger.portable_transfer(plan.id).unwrap_or(false);
        let portable_memory_transferred = ledger
            .portable_memory_transfer(plan.id)
            .unwrap_or(portable_transferred);
        let fallback_note = if status == Status::Confirmed && error.is_none() {
            if ledger.portable_transfer(plan.id) == Some(false) {
                Some(format!(
                    "Moved transcript and Git checkout to {name} (legacy host release: portable task sidecar was omitted)."
                ))
            } else if portable_transferred && !portable_memory_transferred {
                Some(format!(
                    "Moved session and portable task context to {name} (shared memories omitted: memory sharing is disabled on destination link)."
                ))
            } else {
                None
            }
        } else {
            None
        };
        let message = error.cloned().or(fallback_note);
        let receipt = stage.filter(|_| status == Status::Confirmed).map(|stage| {
            json!({
                "operation": plan.id,
                "host": plan.target_host,
                "thread": stage.native,
                "scope": plan.target_scope,
                "portable_task_transferred": portable_transferred,
                "portable_memory_transferred": portable_memory_transferred,
                "portable_task": {
                    "transferred": portable_transferred,
                    "memories_transferred": portable_memory_transferred,
                    "memory_transfer_omitted": portable_transferred && !portable_memory_transferred,
                    "memory_omission_reason": (portable_transferred && !portable_memory_transferred)
                        .then_some("Memory sharing (may_sync_memory) is disabled for this host link."),
                },
            })
        });
        Ok(Some(
            json!({"id":plan.id, "destination":{"id":plan.target_host, "name":name, "origin":origin},
            "phase":phase, "message":message, "receipt":receipt}),
        ))
    }
}

impl Engine {
    pub(super) fn has_reserving_move(&self, scope: &Scope, thread: &str) -> bool {
        self.move_send
            .reserving
            .values()
            .any(|request| &request.scope == scope && request.thread == thread)
    }

    pub(super) fn has_reserving_move_blocking(
        &self,
        scope: &Scope,
        thread: &str,
        next_turn_effect: bool,
    ) -> bool {
        self.move_send.reserving.values().any(|request| {
            &request.scope == scope
                && request.thread == thread
                && (next_turn_effect || request.turn.is_none())
        })
    }

    pub(super) fn publish_move_progress(&mut self, scope: &Scope, native: &str) -> io::Result<()> {
        let Some(progress) =
            self.move_send
                .progress(&self.source_moves.ledger, &self.host_dir, scope, native)?
        else {
            return Ok(());
        };
        let state = self
            .running
            .get_mut(scope)
            .map(|live| &mut live.state)
            .or_else(|| self.cold.get_mut(scope));
        let Some(row) =
            state.and_then(|state| state.sessions.iter_mut().find(|row| row.id == native))
        else {
            return Ok(());
        };
        if row.detail["move"] == progress {
            return Ok(());
        }
        attach_move_progress(row, progress);
        let change = Change::Session {
            session: row.clone(),
        };
        self.broadcast(scope, vec![change])
    }

    pub(super) fn view_source_move_status(
        &mut self,
        scope: &Scope,
        action: &Action,
    ) -> io::Result<bool> {
        let native = match action {
            Action::SelectThread(thread) => thread,
            Action::OpenCatalogRow(row) => &row.id,
            _ => return Ok(false),
        };
        let showing_only_status = self
            .source_moves
            .ledger
            .source_move_at(scope, native)?
            .is_some_and(|(_, phase, _)| {
                matches!(
                    phase,
                    Status::Preparing
                        | Status::Fenced
                        | Status::Released
                        | Status::Committed
                        | Status::Confirmed
                )
            });
        if showing_only_status {
            self.publish_move_progress(scope, native)?;
        }
        Ok(showing_only_status)
    }

    pub(super) fn start_move(
        &mut self,
        client: u64,
        key: String,
        scope: Scope,
        action: MoveSession,
    ) -> io::Result<()> {
        if !scope.route.runtime.supports_session_moves() {
            return Err(io::Error::other(
                "This runtime does not support session moves.",
            ));
        }
        let operation = parse_id(&action.operation)?;
        let destination = parse_id(&action.destination)?;
        if self.host_id == destination || self.move_send.reserving.contains_key(&operation) {
            return Err(io::Error::other(
                "Choose another connected host for this move.",
            ));
        }
        if let Some(plan) = self.source_moves.ledger.source_plan(operation)? {
            if plan.source.scope == scope
                && plan.source.native == action.thread
                && plan.target_host == destination
            {
                return self.reply(client, Server::Ack { id: key });
            }
            return Err(io::Error::other("The request ID belongs to another move."));
        }
        // Reject only non-transferable queues (in-flight sends or local/binary attachments)
        // before reservation negotiation; transferable follow-ups wait until `move-reserve`
        // reveals whether the destination negotiates `portable_task_v1`.
        self.check_move_queue_for_peer(&scope, &action.thread, true)?;
        if self
            .move_send
            .reserving
            .values()
            .any(|request| request.scope == scope && request.thread == action.thread)
        {
            return Err(io::Error::other(
                "The destination is already checking this session.",
            ));
        }
        let live = self
            .running
            .get(&scope)
            .ok_or_else(|| io::Error::other("Open the session before moving it."))?;
        if live.store.state() != &Connection::Ready {
            return Err(io::Error::other(
                "Open the source session before moving it.",
            ));
        }
        if !live
            .state
            .sessions
            .iter()
            .any(|view| view.id == action.thread && is_owned_lead(view))
        {
            return Err(io::Error::other(
                "Open the lead session to move it after its workers finish.",
            ));
        }
        if live.store.is_native_live(&action.thread) || live.store.in_terminal(&action.thread) {
            return Err(io::Error::other(
                "Close the session’s terminal before moving it.",
            ));
        }
        if scope.route.runtime == ox_desk_core::runtime::Runtime::Claude
            && !live.store.has_live_session(&action.thread)
        {
            return Err(io::Error::other("Run this session in OX before moving it."));
        }
        let turn = if action.after_turn {
            Some(
                live.store
                    .transcript(&action.thread)
                    .and_then(|view| view.active_turn())
                    .ok_or_else(|| {
                        io::Error::other("The active turn changed. Open Move session again.")
                    })?
                    .to_owned(),
            )
        } else {
            None
        };
        let (session, source) = self
            .source_moves
            .ledger
            .source_identity(&scope, &action.thread)?;
        let earlier_cancellations: Vec<_> = self
            .source_moves
            .ledger
            .pending_cancellations()?
            .into_iter()
            .filter(|entry| entry.plan.session == session && entry.plan.target_host == destination)
            .collect();
        let links = self.host_dir.clone();
        let actor = self.tx.clone();
        self.move_send.reserving.insert(
            operation,
            Request {
                client,
                key,
                scope,
                thread: action.thread,
                turn,
            },
        );
        thread::spawn(move || {
            let result = (|| {
                let destination = linked_host(&links, destination)?;
                // Clear an earlier reservation before asking the same host to
                // accept this session again. Delivery is idempotent.
                for entry in earlier_cancellations {
                    deliver_cancellation(&destination, &entry)?;
                    let _ = actor.send(Message::MoveSend(Box::new(Outcome::Cancelled(
                        entry,
                        Ok(()),
                    ))));
                }
                let (_, relative) = project_location(&source.scope.project)?;
                reserve(
                    &destination,
                    operation,
                    Proposal {
                        session,
                        source,
                        project_in_checkout: relative.as_os_str().as_bytes().to_vec(),
                    },
                )
            })();
            let _ = actor.send(Message::MoveSend(Box::new(Outcome::Reserved(
                operation, result,
            ))));
        });
        Ok(())
    }

    pub(super) fn move_command(&mut self, scope: &Scope, command: &Action) -> io::Result<()> {
        let id = match command {
            Action::CancelMove(id) | Action::CheckMove(id) | Action::RetryMove(id) => parse_id(id)?,
            _ => return Err(io::Error::other("Unknown move action.")),
        };
        let plan = self
            .source_moves
            .ledger
            .source_plan(id)?
            .filter(|plan| &plan.source.scope == scope)
            .ok_or_else(|| io::Error::other("This move belongs to another session."))?;
        if matches!(command, Action::CancelMove(_)) {
            self.source_moves.ledger.cancel_source(&plan)?;
        }
        self.move_send.errors.remove(&id);
        self.move_send.activations.remove(&id);
        self.move_send.reopening.remove(&id);
        if matches!(command, Action::RetryMove(_)) {
            let ledger = &self.source_moves.ledger;
            let status = ledger.source_status(&plan)?;
            if status == Status::Preparing
                || (status == Status::Queued && ledger.queued_result_seen(&plan)?)
            {
                self.ensure(scope, None)?;
                self.advance_source_moves()?;
            }
        }
        if matches!(command, Action::CheckMove(_)) {
            self.source_moves.retry_refused_release(id);
            self.advance_source_moves()?;
        }
        self.publish_move_progress(scope, &plan.source.native)?;
        self.drive_move_transfers()
    }

    pub(super) fn move_outcome(&mut self, outcome: Outcome) -> io::Result<()> {
        let (plan, result) = match outcome {
            Outcome::Cancelled(cancelled, result) => {
                let id = cancelled.plan.id;
                match result {
                    Ok(()) => {
                        self.source_moves.ledger.confirm_cancellation(&cancelled)?;
                        self.move_send.cancellations.remove(&id);
                    }
                    Err(error) => {
                        if let Some(delivery) = self.move_send.cancellations.get_mut(&id) {
                            *delivery = CancellationDelivery::RetryAfter(
                                Instant::now() + Duration::from_secs(30),
                            );
                            ox_host_service::errlog::record(&format!(
                                "move cancellation could not reach the destination: {error}"
                            ));
                        }
                    }
                }
                return Ok(());
            }
            Outcome::Reserved(id, result) => {
                let Some(request) = self.move_send.reserving.remove(&id) else {
                    return Ok(());
                };
                let result = result.and_then(|(plan, negotiated)| {
                    let prep = match request.turn {
                        Some(turn) => {
                            self.queue_move_for_turn_with_negotiation(&plan, turn, negotiated)
                        }
                        None => self.prepare_source_move_for_peer_with_negotiation(
                            &plan, false, negotiated,
                        ),
                    };
                    if let Err(err) = prep {
                        // Best-effort cleanup of the unused destination reservation so a
                        // subsequent move attempt can reuse or replace the session cleanly.
                        let links = self.host_dir.clone();
                        let cancelled = Cancelled { plan };
                        thread::spawn(move || {
                            if let Ok(dest) = linked_host(&links, cancelled.plan.target_host) {
                                let _ = deliver_cancellation(&dest, &cancelled);
                            }
                        });
                        return Err(err);
                    }
                    self.publish_move_progress(&plan.source.scope, &plan.source.native)
                });
                let frame = match result {
                    Ok(_) => Server::Ack { id: request.key },
                    Err(error) => Server::Error {
                        id: Some(request.key),
                        message: error.to_string(),
                    },
                };
                self.reply(request.client, frame)?;
                return self.drive_move_transfers();
            }
            Outcome::Prepared(plan, result) => {
                if self.source_moves.ledger.source_status(&plan)? != Status::Preparing {
                    self.move_send.transferring.remove(&plan.id);
                    return Ok(());
                }
                let result = result.and_then(|(archive, prepared, memory_transferred)| {
                    let supports_portable = self
                        .source_moves
                        .ledger
                        .portable_transfer(plan.id)
                        .unwrap_or(false);
                    self.source_moves.ledger.set_portable_negotiation(
                        plan.id,
                        supports_portable,
                        memory_transferred,
                    )?;
                    self.bind_move_manifest(&plan, archive)?;
                    self.stage_source_move(plan.target_host, &prepared)
                        .map(|_| ())
                });
                (plan, result)
            }
            Outcome::Activated(plan, result) => {
                // The thread is committed to the destination and writable on
                // neither host until the destination hears of it. A
                // destination that was out of reach is told again without
                // waiting for someone to press Retry.
                match &result {
                    Err(error) if unreached(error) => {
                        let failures = self
                            .move_send
                            .activations
                            .get(&plan.id)
                            .map_or(1, |(failures, _)| failures + 1);
                        self.move_send.activations.insert(
                            plan.id,
                            (failures, Instant::now() + activation_wait(failures)),
                        );
                    }
                    _ => {
                        self.move_send.activations.remove(&plan.id);
                    }
                }
                let result =
                    result.and_then(|receipt| self.confirm_move(plan.target_host, &receipt));
                (plan, result)
            }
        };
        self.move_send.transferring.remove(&plan.id);
        if let Err(error) = result {
            self.move_send.errors.insert(plan.id, error.to_string());
        }
        self.publish_move_progress(&plan.source.scope, &plan.source.native)?;
        self.drive_move_transfers()
    }

    pub(super) fn drive_move_transfers(&mut self) -> io::Result<()> {
        self.drive_move_cancellations()?;
        let pending = self.source_moves.ledger.pending_sources()?;
        // A move that is no longer committed and waiting has nothing to retry.
        self.move_send.activations.retain(|id, _| {
            pending
                .iter()
                .any(|(plan, phase)| plan.id == *id && *phase == Status::Committed)
        });
        for (plan, phase) in pending {
            if phase == Status::Committed
                && !self.move_send.transferring.contains(&plan.id)
                && self
                    .move_send
                    .activations
                    .get(&plan.id)
                    .is_some_and(|(_, at)| *at <= Instant::now())
            {
                self.move_send.errors.remove(&plan.id);
            }
            self.publish_move_progress(&plan.source.scope, &plan.source.native)?;
            if self.move_send.transferring.contains(&plan.id)
                || self.move_send.errors.contains_key(&plan.id)
            {
                continue;
            }
            let work = match phase {
                Status::Preparing => {
                    if self.abort_unsafe_queued_prompt_move(&plan)? {
                        continue;
                    }
                    if !self.restore_source_move_history(&plan) {
                        continue;
                    }
                    // A client can send to a moved session without opening its
                    // timeline first. Carry the existing archive on every hop.
                    match self.load_moved_history(&plan.source.scope, &plan.source.native, false) {
                        Ok(true) => self.process_scope(&plan.source.scope, vec![], true)?,
                        Ok(false) => {}
                        Err(error) => {
                            self.move_send.errors.insert(plan.id, error.to_string());
                            continue;
                        }
                    }
                    let Ok(timeline) = self.move_source_timeline(&plan) else {
                        continue;
                    };
                    if timeline.detail["older"] == true {
                        if self.load_moved_history(&plan.source.scope, &plan.source.native, true)? {
                            self.process_scope(&plan.source.scope, vec![], true)?;
                            continue;
                        }
                        let live = self
                            .running
                            .get_mut(&plan.source.scope)
                            .expect("move timeline has a live scope");
                        if let Err(error) = live.store.load_older(&plan.source.native) {
                            self.move_send.errors.insert(plan.id, error.to_string());
                        }
                        continue;
                    }
                    let Some(row) = self.running[&plan.source.scope]
                        .state
                        .sessions
                        .iter()
                        .find(|row| row.id == plan.source.native)
                    else {
                        continue;
                    };
                    let presentation = Presentation::from(row);
                    let context_chips = self.running[&plan.source.scope]
                        .store
                        .contexts(Some(&plan.source.native))
                        .iter()
                        .map(ComposerContext::label)
                        .collect();
                    let workers =
                        self.collect_portable_workers(&plan.source.scope, &plan.source.native);
                    let pr_watch_summary = self
                        .pr_watches
                        .get(&plan.source.scope, &plan.source.native)
                        .map(|pr| pr.summary_line());
                    let supports_portable = self
                        .source_moves
                        .ledger
                        .portable_transfer(plan.id)
                        .unwrap_or(false);
                    let allow_memory_transfer = supports_portable
                        && self
                            .source_moves
                            .ledger
                            .portable_memory_transfer(plan.id)
                            .unwrap_or(false);
                    let queued_prompts = self
                        .ledger
                        .restore_queues(&plan.source.scope)
                        .0
                        .remove(&plan.source.native);
                    let archive_already_bound =
                        self.source_moves.ledger.source_archive(&plan)?.is_some();
                    let extras = MoveSidecarExtras {
                        host_dir: self.host_dir.clone(),
                        codex_home: self.config.codex_home.clone(),
                        context_chips,
                        workers,
                        pr_watch_summary,
                        queued_prompts,
                        allow_memory_transfer,
                    };
                    Work::Prepare {
                        presentation,
                        timeline: timeline.clone(),
                        extras,
                        supports_portable,
                        archive_already_bound,
                    }
                }
                Status::Committed => Work::Activate(self.committed_move(&plan)?),
                _ => continue,
            };
            self.move_send.transferring.insert(plan.id);
            let state = self.state_dir.clone();
            let links = self.host_dir.clone();
            let actor = self.tx.clone();
            thread::spawn(move || {
                let outcome = match work {
                    Work::Prepare {
                        presentation,
                        timeline,
                        mut extras,
                        supports_portable,
                        archive_already_bound,
                    } => {
                        let result = (|| {
                            let destination = linked_host(&links, plan.target_host)?;
                            if supports_portable
                                && extras.allow_memory_transfer
                                && !archive_already_bound
                            {
                                let local_ok = ox_host_web::local_peer_memory_policy_allows(
                                    &links,
                                    &plan.target_host.to_string(),
                                )?;
                                let peer_ok = if local_ok {
                                    Sender {
                                        destination: &destination,
                                    }
                                    .may_sync_memory(&plan.source.host.to_string())?
                                } else {
                                    false
                                };
                                if !local_ok || !peer_ok {
                                    extras.allow_memory_transfer = false;
                                }
                            }
                            let mut bundle = Bundle::capture_with_extras(
                                &state,
                                &plan,
                                presentation,
                                &timeline,
                                extras.clone(),
                            )?;
                            let mut wire_manifest = bundle.manifest_for_peer(supports_portable);
                            let prepared = match prepare_with_manifest(
                                &destination,
                                &plan,
                                &bundle,
                                &wire_manifest,
                            ) {
                                Ok(prepared) => prepared,
                                Err(err)
                                    if supports_portable
                                        && extras.allow_memory_transfer
                                        && !archive_already_bound
                                        && ox_host_web::move_manifest::is_memory_sharing_disabled_error(
                                            &err,
                                        ) =>
                                {
                                    extras.allow_memory_transfer = false;
                                    bundle = bundle.without_memories(&state, &plan)?;
                                    wire_manifest = bundle.manifest_for_peer(true);
                                    prepare_with_manifest(
                                        &destination,
                                        &plan,
                                        &bundle,
                                        &wire_manifest,
                                    )?
                                }
                                Err(err) => return Err(err),
                            };
                            let archive = ArchivePin {
                                manifest: wire_manifest.sha256()?,
                                transcript: wire_manifest.transcript.sha256,
                            };
                            Ok((
                                archive,
                                prepared,
                                supports_portable && extras.allow_memory_transfer,
                            ))
                        })();
                        Outcome::Prepared(plan, result)
                    }
                    Work::Activate(commit) => {
                        let result = linked_host(&links, plan.target_host)
                            .and_then(|destination| activate(&destination, &state, &commit));
                        Outcome::Activated(plan, result)
                    }
                };
                let _ = actor.send(Message::MoveSend(Box::new(outcome)));
            });
        }
        Ok(())
    }

    pub(super) fn restore_source_move_history(&mut self, plan: &Plan) -> bool {
        if self.move_send.errors.contains_key(&plan.id) {
            return false;
        }
        match self.reopen_source_move_history(plan) {
            Ok(ready) => ready,
            Err(error) => {
                self.move_send.errors.insert(plan.id, error.to_string());
                false
            }
        }
    }

    fn reopen_source_move_history(&mut self, plan: &Plan) -> io::Result<bool> {
        let scope = &plan.source.scope;
        let thread = &plan.source.native;
        if !self.running.contains_key(scope) {
            self.ensure(scope, None)?;
        }
        let live = self.running.get_mut(scope).expect("source route opened");
        match live.store.state() {
            Connection::Connecting => return Ok(false),
            Connection::Ready => {}
            _ => {
                return Err(io::Error::other(
                    "Reconnect the source runtime and retry the move.",
                ));
            }
        }
        if live.store.is_native_live(thread) {
            return Err(io::Error::other(
                "Close the session in the other runtime before moving it.",
            ));
        }
        let transcript = live.store.transcript(thread);
        if transcript.is_some_and(|view| view.is_loading()) {
            return Ok(false);
        }
        if transcript.is_some_and(|view| view.is_ready())
            && live.store.move_writer_group(thread).is_some()
        {
            self.move_send.reopening.remove(&plan.id);
            return Ok(true);
        }
        if self.move_send.reopening.get(&plan.id) == Some(&live.generation) {
            return Err(io::Error::other(
                transcript
                    .and_then(|view| view.error())
                    .unwrap_or("The source history could not be reopened."),
            ));
        }
        if live.store.catalog_row(thread).is_none()
            && let Some(row) = live.recovered.iter().find(|row| row.id == *thread)
        {
            live.store
                .adopt_catalog_row(serde_json::from_value(row.detail["row"].clone())?)?;
        }
        live.store.reopen_move_source_writer(thread)?;
        self.move_send.reopening.insert(plan.id, live.generation);
        Ok(false)
    }

    fn drive_move_cancellations(&mut self) -> io::Result<()> {
        for entry in self.source_moves.ledger.pending_cancellations()? {
            let id = entry.plan.id;
            if match self.move_send.cancellations.get(&id) {
                Some(CancellationDelivery::Sending) => true,
                Some(CancellationDelivery::RetryAfter(at)) => *at > Instant::now(),
                None => false,
            } {
                continue;
            }
            self.move_send
                .cancellations
                .insert(id, CancellationDelivery::Sending);
            let links = self.host_dir.clone();
            let actor = self.tx.clone();
            thread::spawn(move || {
                let result = linked_host(&links, entry.plan.target_host)
                    .and_then(|destination| deliver_cancellation(&destination, &entry));
                let _ = actor.send(Message::MoveSend(Box::new(Outcome::Cancelled(
                    entry, result,
                ))));
            });
        }
        Ok(())
    }
}

fn attach_move_progress(row: &mut ox_desk_core::host_protocol::SessionView, progress: Value) {
    row.detail["move"] = progress;
    if !row.capabilities.iter().any(|value| value == "move_session") {
        row.capabilities.push("move_session".into());
    }
}

fn is_owned_lead(row: &ox_desk_core::host_protocol::SessionView) -> bool {
    row.detail["owned"] == true && row.parent.is_none() && row.detail["worker"] != true
}

enum Work {
    Prepare {
        presentation: Presentation,
        timeline: Timeline,
        extras: MoveSidecarExtras,
        supports_portable: bool,
        archive_already_bound: bool,
    },
    Activate(Commit),
}

fn deliver_cancellation(destination: &SavedHost, cancelled: &Cancelled) -> io::Result<()> {
    let plan = &cancelled.plan;
    let receipt = Sender { destination }.cancel(&Cancellation {
        source: plan.source.host.to_string(),
        target: plan.target_host.to_string(),
        transfer: plan.id.to_string(),
        cancelled_plan: serde_json::to_string(plan)?,
    })?;
    if receipt["cancelled"] != true {
        return Err(io::Error::other(
            "The destination did not acknowledge the cancellation.",
        ));
    }
    Ok(())
}

/// Cached parsed `worker-links.json`, invalidated whenever the file's
/// `(dev, ino, size, mtime, mtime_nsec)` changes or the file disappears.
fn cached_worker_links(path: &Path) -> io::Result<Vec<SavedHost>> {
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    type Key = (u64, u64, u64, i64, i64);
    type Cache = HashMap<PathBuf, (Key, Result<Vec<SavedHost>, String>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            cache.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let key = (
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
    );
    if let Some((k, hit)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(path)
        && *k == key
    {
        return hit.clone().map_err(io::Error::other);
    }
    let result = match ox_host_web::paired_hosts::worker_links(path) {
        Ok(hosts) => Ok(hosts),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            cache.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
            return Ok(Vec::new());
        }
        Err(e) => Err(e.to_string()),
    };
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), (key, result.clone()));
    result.map_err(io::Error::other)
}

/// The paired host `id`, from the registry in the host's own state directory,
/// which a second engine shares with the primary.
fn linked_host(links: &Path, id: Uuid) -> io::Result<SavedHost> {
    let id = id.to_string();
    cached_worker_links(&links.join("worker-links.json"))?
        .into_iter()
        .find(|candidate| candidate.id == id)
        .ok_or_else(|| io::Error::other("The destination host link is unavailable."))
}

fn parse_id(id: &str) -> io::Result<Uuid> {
    Uuid::parse_str(id)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid host or move ID."))
}

pub(super) fn reserve(
    destination: &SavedHost,
    operation: Uuid,
    proposal: Proposal,
) -> io::Result<(Plan, PortableNegotiation)> {
    let sender = Sender { destination };
    let reserve = Reservation {
        source: proposal.source.host.to_string(),
        target: destination.id.clone(),
        transfer: operation.to_string(),
        proposal: serde_json::to_string(&proposal)?,
    };
    let (receipt, capabilities) = sender.reserve_negotiated(&reserve)?;
    let supports_portable = capabilities
        .iter()
        .any(|cap| cap == PORTABLE_MOVE_CAPABILITY);
    let supports_memory = supports_portable
        && capabilities
            .iter()
            .any(|cap| cap == PORTABLE_MOVE_MEMORY_CAPABILITY);
    let raw = receipt
        .as_str()
        .ok_or_else(|| io::Error::other("The destination did not return a session move plan."))?;
    let plan: Plan = serde_json::from_str(raw)?;
    if plan.id != operation
        || plan.session != proposal.session
        || plan.source != proposal.source
        || plan.target_host.to_string() != destination.id
        || plan.target_scope.route != proposal.source.scope.route
    {
        return Err(io::Error::other(
            "The destination approved a different session move.",
        ));
    }
    Ok((
        plan,
        PortableNegotiation {
            sidecar: supports_portable,
            memory: supports_memory,
        },
    ))
}

#[allow(dead_code)]
pub(super) fn prepare(
    destination: &SavedHost,
    plan: &Plan,
    bundle: &Bundle,
) -> io::Result<Prepared> {
    prepare_with_manifest(destination, plan, bundle, &bundle.manifest)
}

pub(super) fn prepare_with_manifest(
    destination: &SavedHost,
    plan: &Plan,
    bundle: &Bundle,
    manifest: &Manifest,
) -> io::Result<Prepared> {
    let offer = offer(destination, plan, manifest)?;
    let prepared: Prepared = Sender { destination }.prepare(&offer, bundle.directory())?;
    if prepared.plan != *plan || prepared.stage.digest != offer.manifest.sha256()? {
        return Err(io::Error::other(
            "The destination prepared different move files.",
        ));
    }
    Ok(prepared)
}

pub(super) fn activate(
    destination: &SavedHost,
    state: &Path,
    commit: &Commit,
) -> io::Result<Activated> {
    let plan = &commit.prepared.plan;
    let bundle = Bundle::recover(state, plan)?;
    let legacy_manifest = bundle.manifest_for_peer(false);
    let selected_manifest = if bundle.manifest.sha256()? == commit.prepared.stage.digest {
        &bundle.manifest
    } else if legacy_manifest.sha256()? == commit.prepared.stage.digest {
        &legacy_manifest
    } else {
        return Err(io::Error::other(
            "The staged files differ from the committed move.",
        ));
    };
    let offer = offer(destination, plan, selected_manifest)?;
    let activated: Activated =
        serde_json::from_value(Sender { destination }.activate(&offer, commit)?)?;
    if activated.commit != *commit {
        return Err(io::Error::other(
            "The destination confirmed a different move.",
        ));
    }
    Ok(activated)
}

fn offer(destination: &SavedHost, plan: &Plan, manifest: &Manifest) -> io::Result<Offer> {
    if destination.id != plan.target_host.to_string() {
        return Err(io::Error::other("The saved link belongs to another host."));
    }
    Ok(Offer {
        source: plan.source.host.to_string(),
        target: destination.id.clone(),
        transfer: plan.id.to_string(),
        manifest: manifest.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_worker_links_caches_by_metadata_and_invalidates_on_change_or_removal() {
        let dir = tempfile::tempdir().unwrap();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let links = dir.path().join("worker-links.json");

        // Missing file returns empty without error.
        assert!(cached_worker_links(&links).unwrap().is_empty());
        assert!(linked_host(dir.path(), id_a).is_err());

        let write_links = |entries: &[(Uuid, &str)]| {
            let body: Vec<_> = entries
                .iter()
                .map(|(id, name)| {
                    json!({
                        "id": id.to_string(),
                        "name": name,
                        "origin": format!("https://{name}.example"),
                        "key_id": "key-1",
                        "storage": "Keychain"
                    })
                })
                .collect();
            std::fs::write(&links, serde_json::to_vec(&body).unwrap()).unwrap();
        };

        write_links(&[(id_a, "alpha")]);
        let first = linked_host(dir.path(), id_a).unwrap();
        assert_eq!(first.name, "alpha");
        let second = linked_host(dir.path(), id_a).unwrap();
        assert_eq!(second.name, "alpha");

        // Replacing the file with a different size/content invalidates the cache.
        write_links(&[(id_a, "alpha-updated"), (id_b, "beta-host")]);
        assert_eq!(linked_host(dir.path(), id_a).unwrap().name, "alpha-updated");
        assert_eq!(linked_host(dir.path(), id_b).unwrap().name, "beta-host");

        // Removing the file invalidates the cached entries immediately.
        std::fs::remove_file(&links).unwrap();
        assert!(cached_worker_links(&links).unwrap().is_empty());
        assert!(linked_host(dir.path(), id_a).is_err());
    }
}
