//! The one approval tap the phone is following.
//!
//! A notification tap names exactly one opaque `ox.approval_ref`. It is
//! captured together with the pairing it arrived under and a generation:
//! a newer tap replaces an older one, a lookup that finishes for a superseded
//! tap has no effect, and a completion from before a pairing change or an
//! explicit unpair cannot open anything.
//!
//! A tap carries no decision, prompt text, token or command. It only says
//! which address to open. Once the ordinary subscription has the scope, the
//! caller confirms the asking thread's live approval reference against the
//! captured one; anything else settles as calm feedback and changes nothing.

use ox_desk_core::{
    host_protocol::{Scope, Server},
    links::LinkEvent,
};
use ox_host_web::approval_ref;

/// Inspect the first signed frame without applying it. A valid snapshot can
/// name a different or resolved ask, which is distinct from a wrong scope.
pub(crate) fn snapshot_reference(
    event: &LinkEvent,
    scope: &Scope,
    thread: Option<&str>,
) -> Result<Option<String>, Notice> {
    let LinkEvent::Host(frame) = event else {
        return Err(Notice::Unreachable);
    };
    let Server::Snapshot { scopes, .. } = frame.as_ref() else {
        return Err(Notice::Unreachable);
    };
    let [snapshot] = scopes.as_slice() else {
        return Err(Notice::Unreachable);
    };
    if &snapshot.scope != scope {
        return Err(Notice::Unreachable);
    }
    let Some(first) = snapshot
        .asks
        .iter()
        .find(|ask| ask.thread.as_deref() == thread)
    else {
        return Ok(None);
    };
    // The replica stores the last token for each request ID.
    Ok(snapshot
        .asks
        .iter()
        .rfind(|ask| ask.id == first.id)
        .and_then(|ask| approval_ref::ask_ref(&ask.token)))
}

/// How far the current tap has got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    /// Waiting for the host to name an address.
    Looking,
    /// The host named an address; the UI has not subscribed to it yet.
    Resolved,
    /// The ordinary scope subscription is in flight.
    Subscribing,
    /// The scope is connected and the live ask can be compared with the tap.
    Verifying,
}

/// One calm line for a tap that opened nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Notice {
    /// Unknown, already resolved or no longer waiting on the host.
    Gone,
    /// The host did not answer the lookup.
    Offline,
    /// The named scope could not be subscribed to.
    Unreachable,
    /// The alert could not be bound to the currently open paired host.
    ChoosePairedHost,
}

impl Notice {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Gone => "That approval is no longer waiting on the host.",
            Self::Offline => "That approval could not be checked. The host may be offline.",
            Self::Unreachable => "That approval could not be opened. Check the host connection.",
            Self::ChoosePairedHost => {
                "Open the alert’s host in Paired hosts to review pending approvals."
            }
        }
    }
}

/// The host's answer to one lookup.
pub(crate) enum Lookup<T> {
    /// The live ask's scope and, for an existing thread, its thread.
    Available(T),
    /// Unknown, already resolved or no longer reachable on this host.
    Unavailable,
    /// The host could not be read.
    Offline,
    /// The tapped reference was not one this app can ask about.
    Malformed,
}

impl<T> Lookup<T> {
    fn notice(&self) -> Option<Notice> {
        match self {
            Self::Available(_) => None,
            // A reference this host never minted is indistinguishable from one
            // whose ask is gone, and the app says neither thing.
            Self::Unavailable | Self::Malformed => Some(Notice::Gone),
            Self::Offline => Some(Notice::Offline),
        }
    }
}

/// What the caller should do with a finished lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Resolution {
    /// The current tap has an address; call [`Taps::target`].
    Open,
    /// The current tap opened nothing and left this one calm line.
    Settled(Notice),
    /// A newer tap, another pairing or the user's own navigation won.
    Superseded,
}

struct Pending<T> {
    generation: u64,
    pairing: String,
    reference: String,
    phase: Phase,
    target: Option<T>,
}

/// The approval tap state machine, generic over the app's address type.
pub(crate) struct Taps<T> {
    sequence: u64,
    pending: Option<Pending<T>>,
    notice: Option<Notice>,
}

impl<T: Clone> Taps<T> {
    pub(crate) fn new() -> Self {
        Self {
            sequence: 0,
            pending: None,
            notice: None,
        }
    }

    /// Capture one tapped reference for the pairing that received it.
    ///
    /// Any older tap is replaced, so only the newest tap can open anything.
    pub(crate) fn begin(&mut self, reference: &str, pairing: &str) -> u64 {
        self.sequence = self.sequence.wrapping_add(1);
        if self.sequence == 0 {
            self.sequence = 1;
        }
        self.notice = None;
        let generation = self.sequence;
        self.pending = Some(Pending {
            generation,
            pairing: pairing.to_owned(),
            reference: reference.to_owned(),
            phase: Phase::Looking,
            target: None,
        });
        generation
    }

    pub(crate) fn phase(&self) -> Option<Phase> {
        self.pending.as_ref().map(|pending| pending.phase)
    }

    /// Whether the current tap was captured under this paired host.
    pub(crate) fn bound_to(&self, generation: u64, pairing: &str) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.generation == generation && pending.pairing == pairing)
    }

    /// The current tap's generation and address, once the host named one.
    pub(crate) fn target(&self) -> Option<(u64, T)> {
        let pending = self.pending.as_ref()?;
        pending
            .target
            .clone()
            .map(|target| (pending.generation, target))
    }

    /// Apply a lookup result, but only for the tap that started it.
    pub(crate) fn resolve(
        &mut self,
        generation: u64,
        pairing: &str,
        lookup: Lookup<T>,
    ) -> Resolution {
        let Some(pending) = self.pending.as_ref() else {
            return Resolution::Superseded;
        };
        if pending.generation != generation {
            // A newer tap owns the state; the older result must not touch it.
            return Resolution::Superseded;
        }
        if pending.pairing != pairing {
            // The paired host changed while the lookup was in flight.
            self.pending = None;
            return Resolution::Superseded;
        }
        if let Some(notice) = lookup.notice() {
            self.pending = None;
            self.notice = Some(notice);
            return Resolution::Settled(notice);
        }
        let Lookup::Available(target) = lookup else {
            unreachable!("a lookup with no notice is available");
        };
        if let Some(pending) = self.pending.as_mut() {
            pending.phase = Phase::Resolved;
            pending.target = Some(target);
        }
        Resolution::Open
    }

    /// Move the current tap to `phase`. `false` when it was superseded.
    pub(crate) fn advance(&mut self, generation: u64, phase: Phase) -> bool {
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        if pending.generation != generation {
            return false;
        }
        pending.phase = phase;
        true
    }

    /// Compare the live ask the screen would show with the tap.
    ///
    /// `Some(true)` means the exact tapped ask is live in view. `Some(false)`
    /// means it is gone or its token has rotated, so the tap settles calmly.
    /// `None` means this tap was already superseded.
    pub(crate) fn confirm(&mut self, generation: u64, live: Option<&str>) -> Option<bool> {
        let pending = self.pending.as_ref()?;
        if pending.generation != generation || pending.phase != Phase::Verifying {
            return None;
        }
        let matched = live == Some(pending.reference.as_str());
        self.pending = None;
        if !matched {
            self.notice = Some(Notice::Gone);
        }
        Some(matched)
    }

    /// Settle the current tap with calm feedback. `false` when superseded.
    pub(crate) fn settle(&mut self, generation: u64, notice: Notice) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if pending.generation != generation {
            return false;
        }
        self.pending = None;
        self.notice = Some(notice);
        true
    }

    /// Leave a calm line without touching a tap in flight.
    pub(crate) fn warn(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }

    pub(crate) fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// The user moved on, or this phone was unpaired. Drop the tap silently.
    pub(crate) fn cancel(&mut self) {
        self.pending = None;
        self.notice = None;
    }

    /// Drop a tap captured under another paired host.
    pub(crate) fn host_changed(&mut self, pairing: &str) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.pairing != pairing)
        {
            self.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_scope_frame_names_only_the_visible_ask_for_the_exact_thread() {
        use ox_desk_core::{
            host_protocol::{AskView, Cursor, ScopeState},
            runtime::{RequestId, Route},
        };

        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let other_scope = Scope {
            project: "/other".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let ask = |id: &str, thread: Option<&str>, token: &str| AskView {
            command: None,
            id: RequestId::Text(id.into()),
            token: token.into(),
            thread: thread.map(str::to_owned),
            turn: None,
            item: None,
            choice_details: vec![],
            title: String::new(),
            detail: String::new(),
            choices: vec![],
            questions: vec![],
        };
        let token = "0123456789abcdef0123456789abcdef";
        let first = LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![
                    ask("other", Some("other-thread"), "invalid"),
                    ask("first", Some("thread"), token),
                    ask("later", Some("thread"), "invalid"),
                ],
                transcripts: Default::default(),
                detail: serde_json::Value::Null,
            }],
        }));

        assert_eq!(
            snapshot_reference(&first, &scope, Some("thread")),
            Ok(approval_ref::ask_ref(token))
        );
        assert_eq!(
            snapshot_reference(&first, &scope, Some("missing")),
            Ok(None)
        );
        assert_eq!(snapshot_reference(&first, &scope, None), Ok(None));
        assert_eq!(
            snapshot_reference(&first, &other_scope, Some("thread")),
            Err(Notice::Unreachable)
        );
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Address {
        scope: &'static str,
        thread: Option<&'static str>,
    }

    fn address(scope: &'static str, thread: Option<&'static str>) -> Address {
        Address { scope, thread }
    }

    #[test]
    fn a_lookup_is_bound_to_the_pairing_that_captured_the_tap() {
        let mut taps = Taps::<Address>::new();
        let generation = taps.begin("ref-one", "pair-a");
        assert!(taps.bound_to(generation, "pair-a"));
        assert!(!taps.bound_to(generation, "pair-b"));
        assert!(!taps.bound_to(generation + 1, "pair-a"));
        assert_eq!(
            taps.resolve(
                generation,
                "pair-b",
                Lookup::Available(address("project-a", Some("t1")))
            ),
            Resolution::Superseded,
            "another host's answer must not open this phone's tap"
        );
        assert_eq!(taps.phase(), None);
        assert_eq!(taps.target(), None);
        assert_eq!(taps.notice(), None, "a host change is not the user's error");

        let generation = taps.begin("ref-one", "pair-a");
        assert_eq!(
            taps.resolve(
                generation,
                "pair-a",
                Lookup::Available(address("project-a", Some("t1")))
            ),
            Resolution::Open
        );
        assert_eq!(taps.phase(), Some(Phase::Resolved));
        assert_eq!(
            taps.target(),
            Some((generation, address("project-a", Some("t1"))))
        );
    }

    #[test]
    fn a_newer_tap_replaces_an_older_one_and_its_result_is_ignored() {
        let mut taps = Taps::<Address>::new();
        let older = taps.begin("ref-older", "pair-a");
        let newer = taps.begin("ref-newer", "pair-a");
        assert_ne!(older, newer);

        assert_eq!(
            taps.resolve(
                older,
                "pair-a",
                Lookup::Available(address("project-old", Some("t-old")))
            ),
            Resolution::Superseded
        );
        assert_eq!(
            taps.phase(),
            Some(Phase::Looking),
            "the newer tap is still waiting for its own answer"
        );

        assert_eq!(
            taps.resolve(
                newer,
                "pair-a",
                Lookup::Available(address("project-new", Some("t-new")))
            ),
            Resolution::Open
        );
        assert_eq!(
            taps.target(),
            Some((newer, address("project-new", Some("t-new"))))
        );
    }

    #[test]
    fn an_unavailable_offline_or_malformed_lookup_opens_nothing() {
        for (lookup, notice) in [
            (Lookup::Unavailable, Notice::Gone),
            (Lookup::Offline, Notice::Offline),
            (Lookup::Malformed, Notice::Gone),
        ] {
            let mut taps = Taps::<Address>::new();
            let generation = taps.begin("ref-one", "pair-a");
            assert_eq!(
                taps.resolve(generation, "pair-a", lookup),
                Resolution::Settled(notice)
            );
            assert_eq!(taps.phase(), None);
            assert_eq!(taps.target(), None);
            assert_eq!(taps.notice(), Some(notice));
        }
    }

    #[test]
    fn confirmation_requires_the_exact_live_reference() {
        let mut taps = Taps::<Address>::new();
        let generation = taps.begin("ref-one", "pair-a");
        taps.resolve(
            generation,
            "pair-a",
            Lookup::Available(address("project-a", Some("t1"))),
        );
        assert_eq!(
            taps.confirm(generation, Some("ref-one")),
            None,
            "a tap that has not reached the live view is not compared"
        );
        assert!(taps.advance(generation, Phase::Verifying));
        assert_eq!(
            taps.confirm(generation, Some("ref-one")),
            Some(true),
            "the live ask shown in the thread is the tapped one"
        );
        assert_eq!(taps.phase(), None);
        assert_eq!(taps.notice(), None);

        for live in [None, Some("ref-other")] {
            let generation = taps.begin("ref-one", "pair-a");
            taps.resolve(
                generation,
                "pair-a",
                Lookup::Available(address("project-a", Some("t1"))),
            );
            assert!(taps.advance(generation, Phase::Verifying));
            assert_eq!(
                taps.confirm(generation, live),
                Some(false),
                "a rotated or resolved ask is not this tap"
            );
            assert_eq!(taps.notice(), Some(Notice::Gone));
            assert_eq!(taps.phase(), None);
        }
    }

    #[test]
    fn a_pairing_change_or_unpair_drops_the_tap_and_its_completion() {
        let mut taps = Taps::<Address>::new();
        let generation = taps.begin("ref-one", "pair-a");
        taps.host_changed("pair-a");
        assert_eq!(taps.phase(), Some(Phase::Looking));
        taps.host_changed("pair-b");
        assert_eq!(taps.phase(), None);
        assert_eq!(taps.notice(), None);
        assert_eq!(
            taps.resolve(
                generation,
                "pair-a",
                Lookup::Available(address("project-a", Some("t1")))
            ),
            Resolution::Superseded
        );

        let generation = taps.begin("ref-one", "pair-b");
        taps.cancel();
        assert_eq!(taps.phase(), None);
        assert_eq!(
            taps.resolve(
                generation,
                "pair-b",
                Lookup::Available(address("project-a", Some("t1")))
            ),
            Resolution::Superseded
        );
    }

    #[test]
    fn the_users_own_navigation_drops_a_late_tap() {
        let mut taps = Taps::<Address>::new();
        let generation = taps.begin("ref-one", "pair-a");
        taps.cancel();
        assert_eq!(
            taps.resolve(
                generation,
                "pair-a",
                Lookup::Available(address("project-a", Some("t1")))
            ),
            Resolution::Superseded
        );
        assert_eq!(taps.target(), None);
    }

    #[test]
    fn an_older_open_cannot_settle_the_newer_tap() {
        let mut taps = Taps::<Address>::new();
        let older = taps.begin("ref-older", "pair-a");
        taps.resolve(
            older,
            "pair-a",
            Lookup::Available(address("project-old", Some("t-old"))),
        );
        taps.advance(older, Phase::Subscribing);

        let newer = taps.begin("ref-newer", "pair-a");
        assert!(!taps.settle(older, Notice::Unreachable));
        assert!(!taps.advance(older, Phase::Verifying));
        assert_eq!(taps.phase(), Some(Phase::Looking));
        assert_eq!(taps.notice(), None);
        assert_eq!(
            taps.resolve(newer, "pair-a", Lookup::Unavailable),
            Resolution::Settled(Notice::Gone)
        );
    }

    #[test]
    fn a_warning_never_clears_the_tap_in_flight() {
        let mut taps = Taps::<Address>::new();
        let generation = taps.begin("ref-one", "pair-a");
        taps.warn(Notice::Unreachable);
        assert_eq!(taps.phase(), Some(Phase::Looking));
        assert_eq!(taps.notice(), Some(Notice::Unreachable));
        assert_eq!(
            taps.resolve(generation, "pair-a", Lookup::Unavailable),
            Resolution::Settled(Notice::Gone)
        );
    }

    #[test]
    fn notices_are_calm_lines_without_a_reference() {
        for notice in [
            Notice::Gone,
            Notice::Offline,
            Notice::Unreachable,
            Notice::ChoosePairedHost,
        ] {
            let text = notice.text();
            assert!(!text.is_empty());
            assert!(!text.contains("ref-"));
        }
    }
}
