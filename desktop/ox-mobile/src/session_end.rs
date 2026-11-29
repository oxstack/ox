//! Ending one idle session from the phone's Running processes screen.
//!
//! The phone sends the same typed `Action::EndSession(thread)` the desktop
//! window and the web phone send, on the same signed paired-device session
//! link the process listing uses. The host refuses `EndSession` on a busy
//! thread and on one with no live process, so the idle check and the thread id
//! are enforced where the action runs, not by this screen.
//!
//! This slice is deliberately narrow: one card, which must be one idle session
//! and not the warm draft, and nothing is forced. A Codex row that serves
//! several sessions stays on the host until a later slice offers that.
//!
//! Everything here is pure so the fake-session tests below can drive it with
//! frames a host would send.

use ox_desk_core::{
    actions::Action,
    host_protocol::{Client, ProcessView, Scope, Server},
    runtime::Runtime,
};

/// One session the screen offered to end: its route and the exact thread the
/// host listed. Ending is bound to this pair so a reply or a confirmation that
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
    /// does not end. An OpenCode route is not subscribable from a paired
    /// device, so its card cannot carry the action.
    pub(crate) fn idle(process: &ProcessView) -> Option<Self> {
        if process.running || process.draft || process.scope.route.runtime == Runtime::OpenCode {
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

    /// The typed end the paired link carries. No approval: the web phone's
    /// bridge permits `EndSession` only with `approval: None`, and this slice
    /// never sends `ForceEndSession`.
    pub(crate) fn request(&self, id: &str) -> Client {
        Client::Act {
            id: id.into(),
            scope: self.scope.clone(),
            action: Action::EndSession(self.thread.clone()),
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

/// The confirmation in front of the one end, and the end itself.
///
/// A confirmation is taken exactly once, and a second tap cannot start another
/// action while one is in flight. Both are keyed by the `Target` so a stale
/// tap on an old card cannot end the session now drawn in its place.
#[derive(Default)]
pub(crate) struct Pending {
    confirming: Option<Target>,
    ending: Option<Target>,
}

impl Pending {
    /// Put a card in front of the person. Another card's confirmation replaces
    /// it, but nothing opens while an end is in flight.
    pub(crate) fn confirm(&mut self, target: Target) -> bool {
        if self.ending.is_some() {
            return false;
        }
        self.confirming = Some(target);
        true
    }

    pub(crate) fn confirming(&self) -> Option<&Target> {
        self.confirming.as_ref()
    }

    /// Close the open confirmation without sending anything.
    pub(crate) fn cancel(&mut self) {
        self.confirming = None;
    }

    /// Take the confirmation the person just approved, once. `None` when it is
    /// not the card in front of them any more or an end is already in flight.
    pub(crate) fn begin(&mut self, expect: &Target) -> Option<Target> {
        if self.ending.is_some() || self.confirming.as_ref() != Some(expect) {
            return None;
        }
        let target = self.confirming.take()?;
        self.ending = Some(target.clone());
        Some(target)
    }

    /// Give the in-flight slot back and return what it held.
    pub(crate) fn finish(&mut self) -> Option<Target> {
        self.ending.take()
    }

    pub(crate) fn ending(&self) -> bool {
        self.ending.is_some()
    }

    /// Drop a confirmation whose card a newer host list no longer shows idle.
    pub(crate) fn retain(&mut self, processes: &[ProcessView]) {
        if self
            .confirming
            .as_ref()
            .is_some_and(|target| !target.still_idle(processes))
        {
            self.confirming = None;
        }
    }

    /// Forget both for another host or screen.
    pub(crate) fn reset(&mut self) {
        self.confirming = None;
        self.ending = None;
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
        // A paired device cannot subscribe to an OpenCode route.
        let mut opencode = process(&["one"], false, false);
        opencode.scope.route = Runtime::OpenCode.route(None);
        assert_eq!(Target::idle(&opencode), None);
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
    fn a_confirmation_is_taken_once_and_never_while_ending() {
        let mut pending = Pending::default();
        let card = target();
        assert!(pending.confirm(card.clone()));
        assert_eq!(pending.confirming(), Some(&card));
        let taken = pending.begin(&card).expect("the confirmed card begins");
        assert_eq!(taken, card);
        assert!(pending.ending());
        assert_eq!(pending.begin(&card), None, "one end per confirmation");
        assert!(!pending.confirm(card.clone()), "nothing opens while ending");
        assert_eq!(pending.finish(), Some(card.clone()));
        assert!(!pending.ending());
        assert!(pending.confirm(card.clone()));
        pending.cancel();
        assert_eq!(pending.confirming(), None, "cancel closes it unsent");
        assert!(pending.confirm(card.clone()));
        assert_eq!(pending.begin(&card), Some(card));
    }

    #[test]
    fn a_stale_tap_cannot_start_the_card_now_in_its_place() {
        let mut pending = Pending::default();
        let card = target();
        assert!(pending.confirm(card.clone()));
        let mut other = card.clone();
        other.thread = "two".into();
        assert_eq!(
            pending.begin(&other),
            None,
            "the button belongs to the card it was drawn for"
        );
        assert_eq!(pending.begin(&card), Some(card));
    }

    #[test]
    fn a_refresh_drops_a_confirmation_the_host_no_longer_lists_idle() {
        let mut pending = Pending::default();
        let card = target();
        assert!(pending.confirm(card.clone()));
        pending.retain(&[process(&["one"], false, false)]);
        assert_eq!(pending.confirming(), Some(&card), "still idle, kept");
        pending.retain(&[process(&["one"], true, false)]);
        assert_eq!(pending.confirming(), None, "now busy, closed");
        assert!(pending.confirm(card.clone()));
        pending.retain(&[]);
        assert_eq!(pending.confirming(), None, "gone, closed");
        assert!(pending.confirm(card));
        pending.reset();
        assert_eq!(pending.confirming(), None);
        assert!(!pending.ending());
    }
}
