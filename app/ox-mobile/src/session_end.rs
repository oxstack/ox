//! Ending idle sessions from the phone's Running processes screen.
//!
//! The phone sends the same typed `Action::EndSession(thread)` the desktop
//! window and the web phone send, on the same signed paired-device session
//! link the process listing uses. The host refuses `EndSession` on a busy
//! thread and on one with no live process, so the idle check and the thread id
//! are enforced where the action runs, not by this screen.
//!
//! A session is only offered when it is one idle conversation: a single card
//! that is not the warm draft and not a Codex row serving several sessions. The same rule
//! gates one card and the bulk control, and nothing is ever forced.
//!
//! Everything here is pure so the fake-session tests below can drive it with
//! frames a host would send.

use ox_desk_core::{
    actions::Action,
    host_protocol::{Client, ProcessView, Scope, Server},
};

/// One session the screen offered to end: its route and the exact thread the
/// host listed. Ending is bound to this pair so a reply or a tap that
/// belongs to another card, host or snapshot cannot act.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Target {
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

impl Target {
    /// The card this screen may offer to end.
    ///
    /// The host listed it, it is idle (not running and not the warm draft kept
    /// for new sessions), and it is one session: a Codex process serving
    /// several threads is one card but more than one session, which this slice
    /// does not end.
    pub(crate) fn idle(process: &ProcessView) -> Option<Self> {
        if process.running || process.draft {
            return None;
        }
        let [thread] = process.threads.as_slice() else {
            return None;
        };
        if thread.is_empty() {
            return None;
        }
        Some(Self {
            scope: process.scope.clone(),
            thread: thread.clone(),
        })
    }

    /// The same session in a newer authoritative list.
    pub(crate) fn find<'a>(&self, processes: &'a [ProcessView]) -> Option<&'a ProcessView> {
        processes.iter().find(|process| {
            process.scope == self.scope && process.threads.iter().any(|id| id == &self.thread)
        })
    }

    /// Whether a newer authoritative list still shows this session, idle.
    pub(crate) fn still_idle(&self, processes: &[ProcessView]) -> bool {
        processes
            .iter()
            .any(|process| Self::idle(process).as_ref() == Some(self))
    }

    /// Every non-empty thread owned by a live, non-draft process, including
    /// busy sessions and multi-thread Codex rows.
    pub(crate) fn all_for_process(process: &ProcessView) -> Vec<Self> {
        if process.draft {
            return Vec::new();
        }
        let mut targets = Vec::new();
        for thread in &process.threads {
            if thread.is_empty() {
                continue;
            }
            let target = Self {
                scope: process.scope.clone(),
                thread: thread.clone(),
            };
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets
    }

    /// Every idle thread of a process, supporting multi-thread Codex rows.
    pub(crate) fn idle_threads(process: &ProcessView) -> Vec<Self> {
        if process.running || process.draft {
            return Vec::new();
        }
        Self::all_for_process(process)
    }

    /// The typed end the paired link carries.
    pub(crate) fn request(&self, id: &str) -> Client {
        self.request_with_force(id, false)
    }

    /// The typed force-end for a busy/running thread (`Action::ForceEndSession`).
    pub(crate) fn force_request(&self, id: &str) -> Client {
        self.request_with_force(id, true)
    }

    pub(crate) fn request_with_force(&self, id: &str, force: bool) -> Client {
        Client::Act {
            id: id.into(),
            scope: self.scope.clone(),
            action: if force {
                Action::ForceEndSession(self.thread.clone())
            } else {
                Action::EndSession(self.thread.clone())
            },
            approval: None,
        }
    }
}

/// The host's answer to one end request.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Reply {
    /// `Server::Ack` for this exact request.
    Done,
    /// The host or the bridge refused; the link is still usable.
    Refused(String),
    /// Some other frame on the same subscription.
    Ignored,
}

/// Read a host frame only as the answer to `request`.
pub(crate) fn reply(request: &str, frame: &Server) -> Reply {
    match frame {
        Server::Ack { id } if id == request => Reply::Done,
        Server::Error {
            id: Some(id),
            message,
        } if id == request => Reply::Refused(message.clone()),
        // The bridge answers a refused subscription without an id, and closes
        // the socket on the action that follows, so this is the only message
        // that explains it.
        Server::Error { id: None, message } => Reply::Refused(message.clone()),
        _ => Reply::Ignored,
    }
}

/// One end attempt: the host's answer, and its process list read afterwards.
///
/// The list is `None` when the link broke before it could be read. The screen
/// then asks the host again; it never removes a card on its own.
pub(crate) struct Attempt {
    pub(crate) outcome: std::io::Result<()>,
    pub(crate) processes: Option<Vec<ProcessView>>,
}

/// What to tell the person, decided from the host's own answer and list.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Note {
    /// Acknowledged, yet the host still lists the session idle.
    StillListed,
    /// Work started between the card and the action, so the host kept it.
    StartedWork,
    /// The host's own refusal, which the screen shows as the error.
    Refused(String),
}

impl Note {
    pub(crate) fn text(&self) -> String {
        match self {
            Self::StillListed => "The host still lists this session. Refresh to ask again.".into(),
            Self::StartedWork => {
                "This session started work before the end request reached the host, so the host kept it running."
                    .into()
            }
            Self::Refused(message) => message.clone(),
        }
    }

    /// A refusal is the host's error, not a note about a list.
    pub(crate) fn refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }
}

/// The note for one attempt, or `None` when the host's list already says it all.
pub(crate) fn end_note(target: &Target, attempt: &Attempt) -> Option<Note> {
    let listed = attempt
        .processes
        .as_deref()
        .and_then(|processes| target.find(processes));
    match &attempt.outcome {
        Ok(()) => listed
            .filter(|process| !process.running && !process.draft)
            .map(|_| Note::StillListed),
        Err(error) => match attempt.processes.as_deref() {
            // The card ended after all, by another client or an earlier reply:
            // the list is the answer, so say nothing over it.
            Some(_) if listed.is_none() => None,
            Some(_) if listed.is_some_and(|process| process.running) => Some(Note::StartedWork),
            Some(_) => Some(Note::Refused(error.to_string())),
            // No list: there is nothing to classify against, so repeat the
            // refusal and let the screen refresh.
            None => Some(Note::Refused(error.to_string())),
        },
    }
}

/// The sessions a bulk control may offer, from one host snapshot.
///
/// This is exactly the set of cards that offer "End", so the label and the
/// action agree. A session listed twice is offered once.
pub(crate) fn idle_targets(processes: &[ProcessView]) -> Vec<Target> {
    let mut targets = Vec::new();
    for process in processes {
        if let Some(target) = Target::idle(process)
            && !targets.contains(&target)
        {
            targets.push(target);
        }
    }
    targets
}

/// The frozen targets that an authoritative fresh snapshot still shows as one
/// idle session.
///
/// The bulk control is labelled from the list the person saw. Asking the host
/// again before dispatch keeps that promise: a session that started a turn,
/// became the warm draft, grew into a group or disappeared is left alone, and
/// a session that appeared after the label is not silently added.
pub(crate) fn still_idle_targets(frozen: &[Target], processes: &[ProcessView]) -> Vec<Target> {
    frozen
        .iter()
        .filter(|target| target.still_idle(processes))
        .cloned()
        .collect()
}

/// Every answer to one bulk end, in the order the phone sent them, and the
/// host's process list read afterwards.
///
/// `outcomes` may be shorter than the targets when the link broke part way
/// through, and `processes` is `None` then: the screen may not claim what
/// happened without the host's list.
pub(crate) struct BulkAttempt {
    pub(crate) outcomes: Vec<std::io::Result<()>>,
    pub(crate) processes: Option<Vec<ProcessView>>,
    /// False when the link could not be opened, so no request was sent.
    pub(crate) dispatched: bool,
}

impl BulkAttempt {
    /// Nothing was dispatched: opening the link or asking for the list failed.
    pub(crate) fn failed(error: std::io::Error) -> Self {
        Self {
            outcomes: vec![Err(error)],
            processes: None,
            dispatched: false,
        }
    }
}

/// What to tell the person after a bulk end, decided from the host's own list.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BulkNote {
    pub(crate) text: String,
    pub(crate) failed: bool,
}

/// The note for one bulk attempt.
///
/// `shown` is how many sessions the control's label offered; `targets` is the
/// subset the fresh snapshot still found idle and the phone sent. Only the
/// host's list can say what happened: a request the host acknowledged is not
/// proof the session ended, and a request that failed mid-transfer is not
/// proof it did not. The count comes from the sent targets that the returned
/// list no longer names, so a partial end is reported as partial, and a
/// session that changed before dispatch is reported as not ended rather than
/// silently dropped from the count.
pub(crate) fn bulk_note(shown: usize, targets: &[Target], attempt: &BulkAttempt) -> BulkNote {
    let requested = targets.len();
    let skipped = shown.saturating_sub(requested);
    let refusals: Vec<String> = attempt
        .outcomes
        .iter()
        .filter_map(|outcome| outcome.as_ref().err().map(ToString::to_string))
        .collect();
    let first_refusal = refusals.first().map(String::as_str);
    let Some(processes) = attempt.processes.as_deref() else {
        let text = match (attempt.dispatched, first_refusal) {
            (false, Some(error)) => {
                format!("No idle sessions ended: {error}. Refresh to see the host's list.")
            }
            (false, None) => "No idle sessions ended.".into(),
            (true, Some(error)) => {
                format!(
                    "Some idle sessions may not have ended: {error}. Refresh to see the host's list."
                )
            }
            (true, None) => {
                "The host's list could not be read after ending. Refresh to see what ended.".into()
            }
        };
        return BulkNote { text, failed: true };
    };
    let remaining = targets
        .iter()
        .filter(|target| target.find(processes).is_some())
        .count();
    let ended = requested.saturating_sub(remaining);
    let mut text = if ended == 0 {
        "No idle sessions ended.".to_owned()
    } else if skipped > 0 || remaining > 0 {
        format!("Ended {ended} of {shown} idle sessions.")
    } else {
        format!(
            "Ended {ended} idle session{}.",
            if ended == 1 { "" } else { "s" }
        )
    };
    if skipped > 0 {
        text.push_str(&format!(
            " {skipped} {} changed on the host before the request and {} not ended.",
            if skipped == 1 { "session" } else { "sessions" },
            if skipped == 1 { "was" } else { "were" }
        ));
    }
    if remaining > 0 {
        text.push_str(&format!(" The host still lists {remaining}."));
    }
    if ended > 0 {
        text.push_str(" Transcript history is kept.");
    }
    if remaining > 0 {
        if let Some(error) = first_refusal {
            text.push(' ');
            text.push_str(error);
        }
        text.push_str(" Refresh to ask again.");
    }
    BulkNote {
        text,
        failed: ended == 0 && first_refusal.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::{Route, Runtime};

    fn scope() -> Scope {
        Scope {
            project: "/project".into(),
            route: Runtime::Codex.route(None),
        }
    }

    fn process(threads: &[&str], running: bool, draft: bool) -> ProcessView {
        ProcessView {
            kind: "codex".into(),
            scope: scope(),
            project: "/project".into(),
            threads: threads.iter().map(|id| (*id).to_owned()).collect(),
            route: Route::CODEX_SUBSCRIPTION.label(),
            model: None,
            started_at: 0,
            last_activity: 0,
            running,
            draft,
        }
    }

    fn target() -> Target {
        Target::idle(&process(&["one"], false, false)).expect("an idle single session")
    }

    fn attempt(outcome: std::io::Result<()>, processes: Option<Vec<ProcessView>>) -> Attempt {
        Attempt { outcome, processes }
    }

    #[test]
    fn only_an_idle_single_session_card_offers_an_end() {
        let idle = Target::idle(&process(&["one"], false, false)).unwrap();
        assert_eq!(idle.thread, "one");
        assert_eq!(idle.scope, scope());
        // A running turn or a pending approval is never ended from here.
        assert_eq!(Target::idle(&process(&["one"], true, false)), None);
        // The warm draft process is not a conversation.
        assert_eq!(Target::idle(&process(&["draft"], false, true)), None);
        // A Codex row serving several sessions is more than one session.
        assert_eq!(Target::idle(&process(&["one", "two"], false, false)), None);
        assert_eq!(Target::idle(&process(&[], false, false)), None);
        assert_eq!(Target::idle(&process(&[""], false, false)), None);
        // An OpenCode session ends like any other.
        let mut opencode = process(&["one"], false, false);
        opencode.scope.route = Runtime::OpenCode.route(Some("sonnet".into()));
        assert!(Target::idle(&opencode).is_some());
    }

    #[test]
    fn the_request_is_the_typed_end_the_signed_link_carries() {
        let request = target().request("mobile-end-1");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "type": "act",
                "id": "mobile-end-1",
                "scope": scope(),
                "action": {"end_session": "one"},
                "approval": null,
            })
        );
        let Client::Act { action, .. } = request else {
            panic!("an end is an act");
        };
        assert!(matches!(action, Action::EndSession(thread) if thread == "one"));
    }

    #[test]
    fn a_reply_counts_only_for_its_own_request() {
        assert_eq!(
            reply("mine", &Server::Ack { id: "mine".into() }),
            Reply::Done
        );
        assert_eq!(
            reply("mine", &Server::Ack { id: "other".into() }),
            Reply::Ignored
        );
        assert_eq!(
            reply(
                "mine",
                &Server::Error {
                    id: Some("mine".into()),
                    message: "This session is busy.".into()
                }
            ),
            Reply::Refused("This session is busy.".into())
        );
        assert_eq!(
            reply(
                "mine",
                &Server::Error {
                    id: Some("other".into()),
                    message: "Busy.".into()
                }
            ),
            Reply::Ignored
        );
        // The bridge refuses a subscription without naming the request.
        assert_eq!(
            reply(
                "mine",
                &Server::Error {
                    id: None,
                    message: "This session's route is not available on this host.".into()
                }
            ),
            Reply::Refused("This session's route is not available on this host.".into())
        );
    }

    #[test]
    fn the_note_follows_the_host_list_not_the_request() {
        let target = target();
        // The host acknowledged and no longer lists it: nothing to say.
        assert_eq!(
            end_note(
                &target,
                &attempt(Ok(()), Some(vec![process(&["other"], false, false)]))
            ),
            None
        );
        // It was acknowledged but is still listed idle: say so.
        assert_eq!(
            end_note(
                &target,
                &attempt(Ok(()), Some(vec![process(&["one"], false, false)]))
            ),
            Some(Note::StillListed)
        );
        // A refusal after the session started work is explained as that, not as
        // the host's instruction to confirm a forced end this screen lacks.
        assert_eq!(
            end_note(
                &target,
                &attempt(
                    Err(std::io::Error::other(
                        "This session is busy. Confirm ending it, which cancels its running work."
                    )),
                    Some(vec![process(&["one"], true, false)])
                )
            ),
            Some(Note::StartedWork)
        );
        // A refusal with the session still idle is the host's own words.
        assert_eq!(
            end_note(
                &target,
                &attempt(
                    Err(std::io::Error::other(
                        "This session has no live process to end."
                    )),
                    Some(vec![process(&["one"], false, false)])
                )
            ),
            Some(Note::Refused(
                "This session has no live process to end.".into()
            ))
        );
        // A refusal after the card is gone follows the list: it ended anyway.
        assert_eq!(
            end_note(
                &target,
                &attempt(
                    Err(std::io::Error::other("Session host disconnected")),
                    Some(vec![])
                )
            ),
            None
        );
        // With no list to read, repeat the refusal; the screen refreshes.
        assert_eq!(
            end_note(
                &target,
                &attempt(
                    Err(std::io::Error::other("Session host disconnected")),
                    None
                )
            ),
            Some(Note::Refused("Session host disconnected".into()))
        );
        assert!(!Note::StartedWork.refused());
        assert!(Note::Refused("no".into()).refused());
        assert_eq!(
            Note::StillListed.text(),
            "The host still lists this session. Refresh to ask again."
        );
        assert!(
            Note::StartedWork
                .text()
                .contains("started work before the end request")
        );
        assert_eq!(Note::Refused("no".into()).text(), "no");
    }

    #[test]
    fn a_stale_action_must_still_name_a_single_idle_session() {
        let target = target();
        assert!(target.still_idle(&[process(&["one"], false, false)]));
        assert!(!target.still_idle(&[process(&["two"], false, false)]));
        assert!(!target.still_idle(&[process(&["one"], true, false)]));
        assert!(!target.still_idle(&[process(&["one"], false, true)]));
        assert!(!target.still_idle(&[process(&["one", "two"], false, false)]));
        assert!(!target.still_idle(&[]));
    }

    fn target_of(thread: &str) -> Target {
        Target::idle(&process(&[thread], false, false)).expect("an idle single session")
    }

    #[test]
    fn the_bulk_plan_offers_exactly_the_idle_single_sessions() {
        let processes = vec![
            process(&["idle-a"], false, false),
            process(&["idle-b"], false, false),
            // A running turn is never part of a bulk end.
            process(&["running"], true, false),
            // The warm draft is not a conversation.
            process(&["draft"], false, true),
            // More than one session in a row is ambiguous for this slice.
            process(&["group-a", "group-b"], false, false),
            process(&[], false, false),
            // The same card listed twice is still one end.
            process(&["idle-a"], false, false),
        ];
        assert_eq!(
            idle_targets(&processes),
            vec![target_of("idle-a"), target_of("idle-b")]
        );
    }

    #[test]
    fn a_fresh_snapshot_narrows_the_frozen_plan() {
        let frozen = vec![target_of("a"), target_of("b")];
        // "a" started work, "b" is still idle, and "c" appeared after the label.
        // Only "b" is both frozen and still one idle session.
        let fresh = vec![
            process(&["a"], true, false),
            process(&["b"], false, false),
            process(&["c"], false, false),
        ];
        assert_eq!(still_idle_targets(&frozen, &fresh), vec![target_of("b")]);

        // A frozen session that became a draft or part of a group is excluded.
        let fresh = vec![
            process(&["a"], false, true),
            process(&["b", "c"], false, false),
        ];
        assert!(still_idle_targets(&frozen, &fresh).is_empty());

        // A frozen session the host no longer lists is not acted on again.
        assert!(still_idle_targets(&frozen, &[]).is_empty());
    }

    #[test]
    fn the_bulk_note_follows_the_host_list() {
        let frozen = vec![target_of("a"), target_of("b")];
        // Both are gone from the host's list.
        let all_gone = BulkAttempt {
            outcomes: vec![Ok(()), Ok(())],
            processes: Some(vec![process(&["other"], false, false)]),
            dispatched: true,
        };
        assert_eq!(
            bulk_note(2, &frozen, &all_gone),
            BulkNote {
                text: "Ended 2 idle sessions. Transcript history is kept.".into(),
                failed: false,
            }
        );
        // The singular reads right too.
        assert_eq!(
            bulk_note(1, &frozen[..1], &all_gone).text,
            "Ended 1 idle session. Transcript history is kept."
        );
        // A session the fresh snapshot dropped is reported, not forgotten.
        assert_eq!(
            bulk_note(3, &frozen, &all_gone),
            BulkNote {
                text: "Ended 2 of 3 idle sessions. 1 session changed on the host before the request and was not ended. Transcript history is kept."
                    .into(),
                failed: false,
            }
        );

        // One ended, one the host still lists: say both.
        let partial = BulkAttempt {
            outcomes: vec![Ok(()), Ok(())],
            processes: Some(vec![process(&["b"], false, false)]),
            dispatched: true,
        };
        let note = bulk_note(2, &frozen, &partial);
        assert!(!note.failed);
        assert_eq!(
            note.text,
            "Ended 1 of 2 idle sessions. The host still lists 1. Transcript history is kept. Refresh to ask again."
        );

        // Nothing ended and the host refused: the refusal is an error, and the
        // list it still shows is repeated.
        let none = BulkAttempt {
            outcomes: vec![
                Err(std::io::Error::other("This session is busy.")),
                Err(std::io::Error::other("This session is busy.")),
            ],
            processes: Some(vec![
                process(&["a"], false, false),
                process(&["b"], false, false),
            ]),
            dispatched: true,
        };
        let note = bulk_note(2, &frozen, &none);
        assert!(note.failed);
        assert_eq!(
            note.text,
            "No idle sessions ended. The host still lists 2. This session is busy. Refresh to ask again."
        );

        // A link that broke after an acknowledgement cannot say what ended.
        let lost = BulkAttempt {
            outcomes: vec![
                Ok(()),
                Err(std::io::Error::other("Session host disconnected")),
            ],
            processes: None,
            dispatched: true,
        };
        let note = bulk_note(2, &frozen, &lost);
        assert!(note.failed);
        assert!(note.text.contains("may not have ended"));
        assert!(note.text.contains("Session host disconnected"));

        // Nothing was dispatched at all.
        let failed = BulkAttempt::failed(std::io::Error::other("no process list"));
        assert!(failed.processes.is_none());
        assert_eq!(failed.outcomes.len(), 1);
        let note = bulk_note(2, &frozen, &failed);
        assert!(note.failed);
        assert_eq!(
            note.text,
            "No idle sessions ended: no process list. Refresh to see the host's list."
        );
    }

    #[test]
    fn force_end_and_multi_thread_codex_targets_produce_exact_actions() {
        let multi_idle = process(&["codex-1", "codex-2"], false, false);
        assert!(Target::idle(&multi_idle).is_none());
        let idle_threads = Target::idle_threads(&multi_idle);
        assert_eq!(idle_threads.len(), 2);
        assert_eq!(idle_threads[0].thread, "codex-1");
        assert_eq!(idle_threads[1].thread, "codex-2");

        let busy = process(&["busy-1"], true, false);
        assert!(Target::idle_threads(&busy).is_empty());
        let active = Target::all_for_process(&busy);
        assert_eq!(active.len(), 1);
        assert!(matches!(
            active[0].force_request("req-force"),
            Client::Act {
                id,
                scope,
                action: Action::ForceEndSession(thread),
                approval: None,
            } if id == "req-force" && scope == busy.scope && thread == "busy-1"
        ));

        let draft = process(&["warm-draft"], false, true);
        assert!(Target::all_for_process(&draft).is_empty());
    }
}
