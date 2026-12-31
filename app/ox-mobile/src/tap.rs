//! The one notification tap the phone is following.
//!
//! A tap names one opaque reference. It is bound to the pairing it arrived
//! under and a generation:
//! a newer tap replaces an older one, a lookup that finishes for a superseded
//! tap has no effect, and a completion from before a pairing change or an
//! explicit unpair cannot open anything.
//!
//! A tap carries no prompt text, token or command. Once the ordinary
//! subscription has the scope, the caller verifies the exact conversation
//! or matches the reference to a live request. An authenticated notification
//! response also needs the pairing's signed opt-in before it can answer.

use crate::{
    approval_routing::TapHint,
    push::{AlertIntent, AlertKind},
};
use ox_desk_core::{
    actions::Action,
    asks::Ask,
    host_protocol::{Scope, ScopeState, Server},
    links::LinkEvent,
    runtime::RequestId,
    store::{Store, replica},
};
use ox_host_web::approval_ref;
use serde_json::Value;
use std::io;

/// Without an affirmative signed setting from a host whose relay can deliver
/// the actions, even an explicit action opens the request for review.
#[cfg(any(not(all(target_os = "android", feature = "android-fcm")), test))]
pub(crate) fn opted_in_intent(intent: AlertIntent, reply: Option<&Value>) -> AlertIntent {
    let opted_in = reply
        .and_then(|reply| crate::alert_settings::parse_approval_actions(reply).ok())
        .is_some_and(|reply| reply.enabled && reply.supported);
    if opted_in {
        intent
    } else {
        AlertIntent::Default
    }
}

#[cfg(any(all(target_os = "android", feature = "android-fcm"), test))]
pub(crate) fn fcm_opted_in_intent(intent: AlertIntent, reply: Option<&Value>) -> AlertIntent {
    match reply {
        Some(reply) if reply["status"] == "enabled" && reply["fcm_approval_actions"] == true => {
            intent
        }
        _ => AlertIntent::Default,
    }
}

/// An exact request in the open conversation, pinned while reviewing a tap.
pub(crate) struct OpenAsk {
    id: RequestId,
    thread: Option<String>,
    token: String,
}

impl OpenAsk {
    pub(crate) fn reference(&self) -> Option<String> {
        approval_ref::ask_ref(&self.token)
    }

    pub(crate) fn visible<'a>(&self, store: &'a Store, owner: Option<&str>) -> Option<&'a Ask> {
        if owner != self.thread.as_deref()
            || store.command_review_token(&self.id) != Some(self.token.as_str())
        {
            return None;
        }
        let mut matches = store.asks().iter().filter(|ask| ask.id == self.id);
        let ask = matches.next()?;
        (ask.thread.as_deref() == owner && matches.next().is_none()).then_some(ask)
    }

    pub(crate) fn decision(
        &self,
        store: &Store,
        owner: Option<&str>,
        intent: AlertIntent,
    ) -> Option<Action> {
        let choice = self.visible(store, owner)?.lock_screen()?;
        let index = match intent {
            AlertIntent::Default => return None,
            AlertIntent::AllowOnce => choice.allow_once,
            AlertIntent::Deny => choice.deny,
        };
        Some(Action::AnswerAsk(self.id.clone(), index))
    }
}

/// The tapped request can disappear while the conversation is open. Keep the
/// gone state until navigation so another request cannot take over its card.
pub(crate) enum OpenedAsk {
    Live(OpenAsk),
    Gone,
}

impl OpenedAsk {
    pub(crate) fn visible<'a>(&self, store: &'a Store, owner: Option<&str>) -> Option<&'a Ask> {
        match self {
            Self::Live(ask) => ask.visible(store, owner),
            Self::Gone => None,
        }
    }

    /// Return true only for the transition to gone.
    pub(crate) fn reconcile(&mut self, store: &Store, owner: Option<&str>) -> bool {
        if matches!(self, Self::Live(_)) && self.visible(store, owner).is_none() {
            *self = Self::Gone;
            return true;
        }
        false
    }
}

fn exact_ask<'a>(
    asks: impl Iterator<Item = (&'a RequestId, Option<&'a str>, &'a str)>,
    thread: Option<&str>,
    reference: &str,
) -> Option<OpenAsk> {
    let mut matches = asks.filter(|(_, owner, token)| {
        *owner == thread && approval_ref::ask_ref(token).as_deref() == Some(reference)
    });
    let (id, _, token) = matches.next()?;
    matches.next().is_none().then(|| OpenAsk {
        id: id.clone(),
        thread: thread.map(str::to_owned),
        token: token.to_owned(),
    })
}

pub(crate) fn replica_ask(store: &Store, thread: Option<&str>, reference: &str) -> Option<OpenAsk> {
    let ask = exact_ask(
        store.asks().iter().filter_map(|ask| {
            let token = store.command_review_token(&ask.id)?;
            Some((&ask.id, ask.thread.as_deref(), token))
        }),
        thread,
        reference,
    )?;
    ask.visible(store, thread).map(|_| ask)
}

/// Inspect the first signed frame without applying it. A valid snapshot can
/// name a different or resolved ask, which is distinct from a wrong scope.
/// A cross-host open also needs a ready exact scope and an openable row for a
/// thread-bound ask.
pub(crate) fn snapshot_ask(
    event: &LinkEvent,
    scope: &Scope,
    thread: Option<&str>,
    reference: &str,
    cross_host: bool,
) -> Result<Option<OpenAsk>, Notice> {
    let LinkEvent::Host(frame) = event else {
        return Err(Notice::Unreachable);
    };
    let Server::Snapshot { scopes, .. } = frame.as_ref() else {
        return Err(Notice::Unreachable);
    };
    let [snapshot] = scopes.as_slice() else {
        return Err(Notice::Unreachable);
    };
    if cross_host {
        if snapshot.connection != "ready"
            || !crate::move_open::same_scope(&snapshot.scope, scope)
            || thread.is_some_and(|id| !openable_session(snapshot, id))
        {
            return Err(Notice::Unreachable);
        }
    } else if &snapshot.scope != scope {
        return Err(Notice::Unreachable);
    }
    let found = exact_ask(
        snapshot
            .asks
            .iter()
            .map(|ask| (&ask.id, ask.thread.as_deref(), ask.token.as_str())),
        thread,
        reference,
    );
    // The replica stores only one token for an ID. An ambiguous projection
    // cannot safely identify a request to display or answer.
    Ok(found.filter(|found| {
        snapshot
            .asks
            .iter()
            .filter(|ask| ask.id == found.id)
            .count()
            == 1
    }))
}

#[derive(Clone)]
pub(crate) enum Thread {
    Approval(Option<String>, AlertIntent),
    Session(String),
}

pub(crate) enum Verified {
    Approval(Option<String>, OpenAsk, AlertIntent),
    Session(String),
}

impl Thread {
    pub(crate) fn verify(
        &self,
        event: &LinkEvent,
        scope: &Scope,
        reference: &str,
        cross_host: bool,
    ) -> Result<Option<Verified>, Notice> {
        match self {
            Self::Approval(thread, intent) => {
                snapshot_ask(event, scope, thread.as_deref(), reference, cross_host)
                    .map(|ask| ask.map(|ask| Verified::Approval(thread.clone(), ask, *intent)))
            }
            Self::Session(thread) => verify_session(event, scope, thread),
        }
    }
}

fn verify_session(
    event: &LinkEvent,
    scope: &Scope,
    thread: &str,
) -> Result<Option<Verified>, Notice> {
    let LinkEvent::Host(frame) = event else {
        return Err(Notice::Unreachable);
    };
    let Server::Snapshot { scopes, .. } = frame.as_ref() else {
        return Err(Notice::Unreachable);
    };
    let [snapshot] = scopes.as_slice() else {
        return Err(Notice::Unreachable);
    };
    if snapshot.connection != "ready" || !crate::move_open::same_scope(&snapshot.scope, scope) {
        return Err(Notice::Unreachable);
    }
    Ok(openable_session(snapshot, thread).then(|| Verified::Session(thread.to_owned())))
}

pub(crate) fn session_lookup_address(reply: Value) -> io::Result<Option<(Scope, Thread)>> {
    match reply["status"].as_str() {
        Some("available") => {
            let invalid = || io::Error::other("Invalid session alert address");
            let thread = reply["thread"]
                .as_str()
                .filter(|thread| {
                    !thread.is_empty()
                        && thread.len() <= 256
                        && !thread.chars().any(char::is_control)
                })
                .ok_or_else(invalid)?;
            let scope = serde_json::from_value(reply["scope"].clone()).map_err(|_| invalid())?;
            Ok(Some((scope, Thread::Session(thread.into()))))
        }
        Some("unavailable") => Ok(None),
        _ => Err(io::Error::other("Unexpected session alert lookup response")),
    }
}

fn openable_session(snapshot: &ScopeState, id: &str) -> bool {
    // The replica indexes rows using the inner ID. An aliased projection
    // could otherwise overwrite the matching row when the snapshot is applied.
    let mut matches = snapshot
        .sessions
        .iter()
        .filter(|view| view.id == id || view.detail["row"]["id"].as_str() == Some(id));
    let Some(view) = matches.next() else {
        return false;
    };
    view.id == id
        && matches.next().is_none()
        && view
            .capabilities
            .iter()
            .any(|capability| capability == "open")
        && replica::row(view).is_some_and(|row| row.id == id)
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

/// One calm line about the tapped request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Notice {
    /// Unknown, already resolved or no longer waiting on the host.
    Gone,
    /// A request already opened from the alert has left the live view.
    NoLongerWaiting,
    /// The host did not answer the lookup.
    Offline,
    /// The named scope could not be subscribed to.
    Unreachable,
    /// The alert could not be bound to the currently open paired host.
    ChoosePairedHost,
    SessionGone,
    SessionOffline,
    SessionUnreachable,
    SessionChoosePairedHost,
}

impl Notice {
    pub(crate) fn for_kind(self, kind: AlertKind) -> Self {
        match (kind, self) {
            (AlertKind::Session, Self::Gone) => Self::SessionGone,
            (AlertKind::Session, Self::Offline) => Self::SessionOffline,
            (AlertKind::Session, Self::Unreachable) => Self::SessionUnreachable,
            (AlertKind::Session, Self::ChoosePairedHost) => Self::SessionChoosePairedHost,
            _ => self,
        }
    }

    /// Whether following the same alert again can end differently.
    pub(crate) fn can_retry(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::Unreachable | Self::SessionOffline | Self::SessionUnreachable
        )
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Gone => "That request is no longer waiting on the host.",
            Self::NoLongerWaiting => "This request is no longer waiting on the host.",
            Self::Offline => "That request could not be checked. The host may be offline.",
            Self::Unreachable => "That request could not be opened. Check the host connection.",
            Self::ChoosePairedHost => {
                "Open the alert’s host in Paired hosts to review its requests."
            }
            Self::SessionGone => "That session alert is no longer available.",
            Self::SessionOffline => "That session could not be checked. The host may be offline.",
            Self::SessionUnreachable => {
                "That session could not be opened. Check the host connection."
            }
            Self::SessionChoosePairedHost => {
                "Open the alert’s host in Paired hosts to find the session."
            }
        }
    }
}

/// The alert a failed tap came from, so it can be followed once more. It keeps
/// no decision: an Allow or Deny given on the lock screen is never replayed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Again {
    pub(crate) kind: AlertKind,
    pub(crate) reference: String,
    pub(crate) hint: TapHint,
    /// The app has not tried this one again by itself.
    untried: bool,
}

impl Again {
    pub(crate) fn new(kind: AlertKind, reference: &str, hint: &TapHint) -> Self {
        Self {
            kind,
            reference: reference.to_owned(),
            hint: hint.clone(),
            untried: true,
        }
    }

    /// The host is reachable again. True once for each alert the user tapped.
    pub(crate) fn take_automatic(&mut self, notice: Option<Notice>) -> bool {
        notice.is_some_and(Notice::can_retry) && std::mem::take(&mut self.untried)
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
    kind: AlertKind,
    phase: Phase,
    target: Option<T>,
}

/// The notification tap state machine, generic over the app's address type.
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
    pub(crate) fn begin(&mut self, reference: &str, pairing: &str, kind: AlertKind) -> u64 {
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
            kind,
            phase: Phase::Looking,
            target: None,
        });
        generation
    }

    pub(crate) fn phase(&self) -> Option<Phase> {
        self.pending.as_ref().map(|pending| pending.phase)
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn clear_notice(&mut self) {
        self.notice = None;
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

    pub(crate) fn reference(&self, generation: u64) -> Option<&str> {
        let pending = self.pending.as_ref()?;
        (pending.generation == generation).then_some(pending.reference.as_str())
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
            let notice = notice.for_kind(pending.kind);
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

    /// Compare the exact live request found for the tap.
    ///
    /// `Some(true)` means the exact tapped ask is live in view. `Some(false)`
    /// means it is gone or its token has rotated, so the tap settles calmly.
    /// `None` means this tap was already superseded.
    pub(crate) fn confirm(&mut self, generation: u64, live: Option<&str>) -> Option<bool> {
        if !self.verifying(generation, AlertKind::Approval) {
            return None;
        }
        let matched = live == Some(self.reference(generation)?);
        self.pending = None;
        self.notice = (!matched).then_some(Notice::Gone);
        Some(matched)
    }

    /// Finish a session tap after the signed snapshot verified its exact row.
    pub(crate) fn confirm_session(&mut self, generation: u64) -> bool {
        if !self.verifying(generation, AlertKind::Session) {
            return false;
        }
        self.pending = None;
        self.notice = None;
        true
    }

    fn verifying(&self, generation: u64, kind: AlertKind) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.generation == generation
                && pending.phase == Phase::Verifying
                && pending.kind == kind
        })
    }

    /// Settle the current tap with calm feedback. `false` when superseded.
    pub(crate) fn settle(&mut self, generation: u64, notice: Notice) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        if pending.generation != generation {
            return false;
        }
        let notice = notice.for_kind(pending.kind);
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

    use ox_desk_core::{
        actions::Action,
        host_protocol::{AskView, Cursor, SessionView},
        runtime::{RequestId, Route},
        store::{Connection, Profile, Store},
    };
    use serde_json::json;
    use std::{
        sync::{Arc, Mutex},
        time::Instant,
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn checked_reference(
        event: &LinkEvent,
        scope: &Scope,
        thread: Option<&str>,
        cross_host: bool,
    ) -> Result<Option<String>, Notice> {
        let reference = approval_ref::ask_ref(TOKEN).unwrap();
        snapshot_ask(event, scope, thread, &reference, cross_host)
            .map(|found| found.and_then(|ask| ask.reference()))
    }

    fn snapshot(state: ScopeState) -> LinkEvent {
        LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![state],
        }))
    }

    fn approved_thread_snapshot() -> ScopeState {
        let ask = |id: &str, thread: &str, token: &str| AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Text(id.into()),
            token: token.into(),
            thread: Some(thread.into()),
            turn: None,
            item: None,
            choice_details: vec![],
            title: String::new(),
            detail: String::new(),
            choices: vec![],
            questions: vec![],
            held_for_parent: false,
            lock_screen: None,
            secret: None,
        };
        ScopeState {
            scope: Scope {
                project: "/fixture".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![SessionView {
                id: "thread".into(),
                title: "Worker conversation".into(),
                parent: Some("parent".into()),
                status: "needs_input".into(),
                updated_at: 0,
                capabilities: vec!["open".into()],
                detail: json!({"worker": true, "row": {
                    "id": "thread", "cwd": "/fixture/worktree", "modelProvider": "openai",
                    "preview": "", "parentThreadId": "parent",
                }}),
            }],
            asks: vec![
                ask("other", "other-thread", "invalid"),
                ask("first", "thread", TOKEN),
                ask("later", "thread", "invalid"),
            ],
            transcripts: Default::default(),
            detail: json!({"provider": "openai"}),
            synced: Default::default(),
        }
    }

    #[test]
    fn session_alert_checks_an_exact_unambiguous_openable_row_on_its_route() {
        let state = approved_thread_snapshot();
        let scope = state.scope.clone();
        let thread = Thread::Session("thread".into());
        assert!(matches!(
            thread.verify(&snapshot(state.clone()), &scope, "", false),
            Ok(Some(Verified::Session(id))) if id == "thread"
        ));
        let mut wrong_route = state.clone();
        wrong_route.scope.route = Route::codex_api("other/model".into());
        assert!(matches!(
            thread.verify(&snapshot(wrong_route), &scope, "", false),
            Err(Notice::Unreachable)
        ));
        let mut aliased = state.clone();
        let mut duplicate = aliased.sessions[0].clone();
        duplicate.id = "different".into();
        aliased.sessions.push(duplicate);
        assert!(matches!(
            thread.verify(&snapshot(aliased), &scope, "", false),
            Ok(None)
        ));
        let mut closed = state.clone();
        closed.sessions[0].capabilities.clear();
        assert!(matches!(
            thread.verify(&snapshot(closed), &scope, "", false),
            Ok(None)
        ));
    }

    #[test]
    fn a_session_lookup_requires_a_thread_and_cannot_confirm_a_superseded_tap() {
        let scope = approved_thread_snapshot().scope;
        let mut reply = json!({"status":"available","scope":scope,"thread":"thread"});
        assert!(session_lookup_address(reply.clone()).unwrap().is_some());
        reply["thread"] = Value::Null;
        assert!(session_lookup_address(reply).is_err());
        assert!(
            session_lookup_address(json!({"status":"unavailable"}))
                .unwrap()
                .is_none()
        );

        let mut taps = Taps::<()>::new();
        let session = taps.begin("session", "pair", AlertKind::Session);
        assert!(taps.advance(session, Phase::Verifying));
        assert_eq!(taps.confirm(session, Some("session")), None);
        let next = taps.begin("approval", "pair", AlertKind::Approval);
        assert!(!taps.confirm_session(session));
        assert!(taps.advance(next, Phase::Verifying));
        assert_eq!(taps.confirm(next, Some("approval")), Some(true));

        let session = taps.begin("session", "pair", AlertKind::Session);
        assert!(taps.settle(session, Notice::Gone));
        assert_eq!(taps.notice(), Some(Notice::SessionGone));
    }

    #[test]
    fn notification_intent_requires_a_signed_affirmative_setting() {
        for reply in [
            None,
            Some(json!({})),
            Some(json!({"enabled": false, "support": true})),
            Some(json!({"enabled": "true", "support": true})),
            Some(json!({"enabled": true})),
            Some(json!({"enabled": true, "support": false})),
            Some(json!({"enabled": true, "support": "true"})),
            Some(json!({"enabled": true, "support": true, "unexpected": true})),
        ] {
            assert_eq!(
                opted_in_intent(AlertIntent::Deny, reply.as_ref()),
                AlertIntent::Default
            );
        }
        let enabled = json!({"enabled": true, "support": true});
        assert_eq!(
            opted_in_intent(AlertIntent::Deny, Some(&enabled)),
            AlertIntent::Deny
        );
        assert_eq!(
            opted_in_intent(AlertIntent::Default, Some(&enabled)),
            AlertIntent::Default
        );
    }

    #[test]
    fn android_notification_actions_require_confirmed_fcm_mode() {
        for reply in [
            None,
            Some(json!({"enabled": true})),
            Some(json!({"status": "enabled", "fcm_approval_actions": false})),
            Some(json!({"status": "enabled", "fcm_approval_actions": "true"})),
            Some(json!({"status": "pending", "fcm_approval_actions": true})),
        ] {
            assert_eq!(
                fcm_opted_in_intent(AlertIntent::Deny, reply.as_ref()),
                AlertIntent::Default
            );
        }
        let active = json!({"status": "enabled", "fcm_approval_actions": true});
        assert_eq!(
            fcm_opted_in_intent(AlertIntent::Deny, Some(&active)),
            AlertIntent::Deny
        );
    }

    #[test]
    fn notification_decision_uses_the_exact_live_token_and_host_indices() {
        let mut state = approved_thread_snapshot();
        state.asks[1].choices = vec!["First".into(), "Second".into()];
        state.asks[1].lock_screen = Some(ox_desk_core::asks::LockScreenDecisions {
            allow_once: 1,
            deny: 0,
        });
        let first = snapshot(state.clone());
        let owner = Some("thread");
        let reference = approval_ref::ask_ref(TOKEN).unwrap();
        let Some(Verified::Approval(_, ask, AlertIntent::AllowOnce)) =
            Thread::Approval(owner.map(str::to_owned), AlertIntent::AllowOnce)
                .verify(&first, &state.scope, &reference, true)
                .unwrap()
        else {
            panic!("expected the exact approval with its verified intent");
        };
        let forwarded = Arc::new(Mutex::new(Vec::new()));
        let out = forwarded.clone();
        let mut store = Store::remote_client(
            Profile {
                project: state.scope.project.clone(),
                route: state.scope.route.clone(),
                provider: "openai".into(),
            },
            move |action, token| {
                out.lock().unwrap().push((action, token));
                Ok("request-fixture".into())
            },
        );
        store.drain(vec![first], Instant::now());
        assert!(ask.decision(&store, owner, AlertIntent::Default).is_none());
        assert!(
            ask.decision(&store, Some("other-thread"), AlertIntent::Deny)
                .is_none()
        );
        assert!(matches!(
            ask.decision(&store, owner, AlertIntent::Deny),
            Some(Action::AnswerAsk(_, 0))
        ));
        let mut opened = OpenedAsk::Live(replica_ask(&store, owner, &reference).unwrap());
        store
            .dispatch(ask.decision(&store, owner, AlertIntent::AllowOnce).unwrap())
            .unwrap();
        assert!(matches!(
            forwarded.lock().unwrap().as_slice(),
            [(Action::AnswerAsk(id, 1), Some(token))] if id == &state.asks[1].id && token == TOKEN
        ));
        assert!(!opened.reconcile(&store, owner));
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Error {
                id: Some("request-fixture".into()),
                message: "Approval not accepted".into(),
            }))],
            Instant::now(),
        );
        assert!(!opened.reconcile(&store, owner));
        assert_eq!(opened.visible(&store, owner).unwrap().id, state.asks[1].id);

        let mut without_pair = state.clone();
        without_pair.asks[1].lock_screen = None;
        store.drain(vec![snapshot(without_pair)], Instant::now());
        assert!(ask.decision(&store, owner, AlertIntent::Deny).is_none());
        state.asks[1].token = "a3".repeat(16);
        store.drain(vec![snapshot(state)], Instant::now());
        assert!(ask.decision(&store, owner, AlertIntent::Deny).is_none());
        assert!(opened.reconcile(&store, owner));
    }

    #[test]
    fn notification_opens_the_exact_later_question() {
        let mut state = approved_thread_snapshot();
        state.asks[1].choices = vec!["Allow".into(), "Decline".into()];
        state.asks[2].token = "a1".repeat(16);
        state.asks[2].questions = vec![ox_desk_core::asks::Question {
            id: "file".into(),
            question: "Which file?".into(),
            header: "File".into(),
            is_other: true,
            is_secret: false,
            multi_select: false,
            options: None,
        }];
        let expected = approval_ref::ask_ref(&state.asks[2].token).unwrap();
        let scope = state.scope.clone();
        let owner = Some("thread");
        let first = snapshot(state.clone());
        let Some(Verified::Approval(address, verified, AlertIntent::Default)) =
            Thread::Approval(owner.map(str::to_owned), AlertIntent::Default)
                .verify(&first, &scope, &expected, true)
                .unwrap()
        else {
            panic!("the verified notification must still open an approval");
        };
        assert_eq!(address.as_deref(), owner);
        let forwarded = Arc::new(Mutex::new(Vec::new()));
        let out = forwarded.clone();
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            move |action, token| {
                out.lock().unwrap().push((action, token));
                Ok("request-fixture".into())
            },
        );
        store.drain(vec![first], Instant::now());
        assert_eq!(
            store
                .asks()
                .iter()
                .find(|ask| ask.thread.as_deref() == owner)
                .unwrap()
                .id,
            state.asks[1].id,
            "ordinary entry still sees the first request"
        );
        let from_current = replica_ask(&store, owner, &expected).unwrap();
        for exact in [&verified, &from_current] {
            assert_eq!(exact.reference().as_deref(), Some(expected.as_str()));
            let question = exact.visible(&store, owner).unwrap();
            assert_eq!(question.id, state.asks[2].id);
            assert_eq!(question.questions[0].question, "Which file?");
            assert!(exact.visible(&store, Some("other-thread")).is_none());
        }
        assert!(forwarded.lock().unwrap().is_empty());
        store
            .dispatch(Action::AnswerQuestions(
                state.asks[2].id.clone(),
                vec!["README".into()],
            ))
            .unwrap();
        assert!(matches!(
            forwarded.lock().unwrap().as_slice(),
            [(Action::AnswerQuestions(id, answers), Some(token))]
                if id == &state.asks[2].id && answers == &["README"] && token == &state.asks[2].token
        ));

        let mut ambiguous = state.clone();
        let mut duplicate = ambiguous.asks[2].clone();
        duplicate.thread = Some("other-thread".into());
        ambiguous.asks.push(duplicate);
        assert!(
            snapshot_ask(&snapshot(ambiguous), &scope, owner, &expected, true)
                .unwrap()
                .is_none()
        );

        let mut rotated = state.clone();
        rotated.asks[2].token = "a2".repeat(16);
        let mut removed = state.clone();
        removed.asks.pop();
        for stale in [rotated, removed] {
            let mut opened = OpenedAsk::Live(replica_ask(&store, owner, &expected).unwrap());
            let stale = snapshot(stale);
            assert!(
                snapshot_ask(&stale, &scope, owner, &expected, true)
                    .unwrap()
                    .is_none()
            );
            store.drain(vec![stale], Instant::now());
            assert!(replica_ask(&store, owner, &expected).is_none());
            assert!(opened.reconcile(&store, owner));
            assert!(opened.visible(&store, owner).is_none());
            assert!(!opened.reconcile(&store, owner));
            store.drain(vec![snapshot(state.clone())], Instant::now());
            assert!(opened.visible(&store, owner).is_none());
        }
    }

    #[test]
    fn same_host_snapshot_keeps_legacy_scope_and_visible_ask_rules() {
        let mut state = approved_thread_snapshot();
        let scope = state.scope.clone();
        state.scope.project = "/fixture/.".into();
        assert_eq!(
            state.scope, scope,
            "ordinary path equality normalizes this spelling"
        );
        state.connection = "connecting".into();
        state.sessions.clear();
        let first = snapshot(state);
        assert_eq!(
            checked_reference(&first, &scope, Some("thread"), false),
            Ok(approval_ref::ask_ref(TOKEN))
        );
        assert_eq!(
            checked_reference(&first, &scope, Some("missing"), false),
            Ok(None)
        );
        assert_eq!(checked_reference(&first, &scope, None, false), Ok(None));
    }

    #[test]
    fn cross_host_snapshot_rejects_wrong_scope_readiness_and_unopenable_rows() {
        let state = approved_thread_snapshot();
        let scope = state.scope.clone();
        let rejected = |change: fn(&mut ScopeState)| {
            let mut invalid = state.clone();
            change(&mut invalid);
            assert_eq!(
                checked_reference(&snapshot(invalid), &scope, Some("thread"), true),
                Err(Notice::Unreachable)
            );
        };
        rejected(|s| s.connection = "connecting".into());
        rejected(|s| s.scope.project = "/fixture/.".into());
        rejected(|s| s.scope.route = Route::codex_api("provider/model".into()));
        rejected(|s| s.sessions.clear());
        rejected(|s| s.sessions.push(s.sessions[0].clone()));
        rejected(|s| s.sessions[0].capabilities.clear());
        rejected(|s| s.sessions[0].detail = serde_json::Value::Null);
        rejected(|s| s.sessions[0].detail["row"]["id"] = json!("different"));
        rejected(|s| {
            let mut alias = s.sessions[0].clone();
            alias.id = "different".into();
            s.sessions.push(alias);
        });
    }

    #[test]
    fn verified_cross_host_snapshot_projects_a_worker_the_replica_can_select() {
        let state = approved_thread_snapshot();
        let scope = state.scope.clone();
        let first = snapshot(state);
        let live = checked_reference(&first, &scope, Some("thread"), true).unwrap();
        assert_eq!(live, approval_ref::ask_ref(TOKEN));
        assert_eq!(checked_reference(&first, &scope, None, true), Ok(None));

        let mut taps = Taps::new();
        for (reference, expected) in [
            (approval_ref::ask_ref(&"ab".repeat(16)).unwrap(), false),
            (live.clone().unwrap(), true),
        ] {
            let generation = taps.begin(&reference, "destination", AlertKind::Approval);
            assert_eq!(
                taps.resolve(generation, "destination", Lookup::Available(scope.clone())),
                Resolution::Open
            );
            assert!(taps.advance(generation, Phase::Verifying));
            assert_eq!(taps.confirm(generation, live.as_deref()), Some(expected));
        }

        let forwarded = Arc::new(Mutex::new(Vec::new()));
        let out = forwarded.clone();
        let mut store = Store::remote_client(
            Profile {
                project: scope.project,
                route: scope.route,
                provider: String::new(),
            },
            move |action, _| {
                out.lock().unwrap().push(action);
                Ok("request-fixture".into())
            },
        );
        store.drain(vec![first], Instant::now());
        assert_eq!(store.state(), &Connection::Ready);
        let row = store.catalog_row("thread").unwrap();
        assert!(row.worker);
        assert_eq!(row.cwd.to_str(), Some("/fixture/worktree"));
        // This is the selection `show_tapped` makes after applying the snapshot.
        store
            .dispatch(Action::SelectThread("thread".into()))
            .unwrap();
        assert_eq!(store.selected(), Some("thread"));
        assert!(
            matches!(forwarded.lock().unwrap().as_slice(), [Action::SelectThread(id), Action::ReadItems(read, None)] if id == "thread" && read == id)
        );
    }

    #[test]
    fn verified_cross_host_scope_only_ask_needs_no_conversation_row() {
        let mut state = approved_thread_snapshot();
        let scope = state.scope.clone();
        let mut ask = state.asks.remove(1);
        ask.id = RequestId::Text(format!(
            "{}fixture",
            ox_desk_core::asks::YOLO_REQUEST_PREFIX
        ));
        ask.thread = None;
        state.asks = vec![ask];
        state.sessions.clear();
        let reference = approval_ref::ask_ref(TOKEN).unwrap();
        let live = checked_reference(&snapshot(state.clone()), &scope, None, true).unwrap();
        assert_eq!(live.as_deref(), Some(reference.as_str()));
        state.connection = "connecting".into();
        assert_eq!(
            checked_reference(&snapshot(state), &scope, None, true),
            Err(Notice::Unreachable)
        );

        let mut taps = Taps::new();
        let generation = taps.begin(&reference, "destination", AlertKind::Approval);
        assert_eq!(
            taps.resolve(generation, "destination", Lookup::Available(scope)),
            Resolution::Open
        );
        assert!(taps.advance(generation, Phase::Verifying));
        assert_eq!(taps.confirm(generation, live.as_deref()), Some(true));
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
        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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

        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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
        let older = taps.begin("ref-older", "pair-a", AlertKind::Approval);
        let newer = taps.begin("ref-newer", "pair-a", AlertKind::Approval);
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
            let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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
        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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
        taps.warn(Notice::NoLongerWaiting);
        assert_eq!(
            taps.confirm(generation, Some("ref-one")),
            Some(true),
            "the live ask shown in the thread is the tapped one"
        );
        assert_eq!(taps.phase(), None);
        assert_eq!(taps.notice(), None);

        for live in [None, Some("ref-other")] {
            let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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
        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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

        let generation = taps.begin("ref-one", "pair-b", AlertKind::Approval);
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
        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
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
        let older = taps.begin("ref-older", "pair-a", AlertKind::Approval);
        taps.resolve(
            older,
            "pair-a",
            Lookup::Available(address("project-old", Some("t-old"))),
        );
        taps.advance(older, Phase::Subscribing);

        let newer = taps.begin("ref-newer", "pair-a", AlertKind::Approval);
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
        let generation = taps.begin("ref-one", "pair-a", AlertKind::Approval);
        taps.warn(Notice::Unreachable);
        assert_eq!(taps.phase(), Some(Phase::Looking));
        assert_eq!(taps.notice(), Some(Notice::Unreachable));
        assert_eq!(
            taps.resolve(generation, "pair-a", Lookup::Unavailable),
            Resolution::Settled(Notice::Gone)
        );
    }

    #[test]
    fn only_a_host_that_was_away_is_asked_again_and_once_without_the_user() {
        let mut again = Again::new(AlertKind::Approval, "ref-1", &TapHint::Legacy);
        assert!(!again.take_automatic(None));
        assert!(!again.take_automatic(Some(Notice::Gone)));
        assert!(!again.take_automatic(Some(Notice::ChoosePairedHost)));
        assert!(again.take_automatic(Some(Notice::Offline)));
        assert!(!again.take_automatic(Some(Notice::Offline)));
        assert!(Notice::Offline.for_kind(AlertKind::Session).can_retry());
        assert!(Notice::Unreachable.for_kind(AlertKind::Session).can_retry());
        assert!(!Notice::Gone.for_kind(AlertKind::Session).can_retry());
    }

    #[test]
    fn notices_are_calm_lines_without_a_reference() {
        for notice in [
            Notice::Gone,
            Notice::NoLongerWaiting,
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
