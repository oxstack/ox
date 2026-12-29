//! Move destinations for the opened conversation, and the one move it may
//! schedule.
//!
//! The review reads the same authenticated `Client::WorkerHosts` inventory the
//! browser's move controls read, and applies the same scope checks: drop the
//! parent host, and accept only a linked host that is online, supports session
//! moves, accepts them, and runs the conversation's exact route. It sends no
//! action until a person taps a destination, changes no grant, and never moves
//! a conversation that is not running a turn.
//!
//! The one action builds the same typed `Action::MoveSession` the browser's
//! Submit sends: a fresh operation id, the reviewed destination, and
//! `after_turn: true` so the source host waits for the running turn instead of
//! moving under it. Whether the move exists is the source host's answer: the
//! review shows its signed progress once that progress names this operation,
//! and until then says only that it is waiting.

use crate::handoff::Binding;
use ox_desk_core::{
    actions::MoveSession, host_protocol::Server, links::LinkEvent, runtime::Route, store::Store,
};
use serde_json::Value;
use uuid::Uuid;

/// Sent when the host predates the worker inventory this review needs.
pub(crate) const OLDER_HOST: &str =
    "This host does not list move destinations. Update OX on the host, then try again.";
/// No linked host at all.
pub(crate) const NO_HOSTS: &str = "Link a host before moving this session.";
/// Linked hosts exist, none can take moves right now.
pub(crate) const NONE_AVAILABLE: &str = "No connected host can receive this session right now.";
/// The destination turned session moves off for this link.
const MOVES_OFF: &str = "Session moves are off on this host";

/// Every linked host predates session moves.
pub(crate) const ALL_NEED_UPDATE: &str =
    "Update OX on every linked host before it can accept a move.";
/// Every linked host is down.
pub(crate) const ALL_OFFLINE: &str =
    "No linked host is online right now. Start OX on a host and refresh.";
/// What happens to the conversation and working files after a move is confirmed.
pub(crate) const MOVE_EFFECT: &str =
    "OX copies the conversation and working files to the destination.";
/// The action was written to the host, which has not reported the move yet.
pub(crate) const WAITING_CONFIRM: &str = "Waiting for the source host to confirm the move request.";
/// A schedule is out and the connection that could report it is gone.
pub(crate) const RECONNECT_STATUS: &str = "Reconnect to check whether the host accepted the move.";
/// The host already reports a move for this conversation, so a second one is
/// not offered.
pub(crate) const ALSO_MOVING: &str =
    "This conversation already has a move in progress. Its status is in the conversation.";
/// This review belongs to a conversation the phone no longer shows.
pub(crate) const STALE_REVIEW: &str =
    "This review belongs to a conversation that is no longer selected. Open it again.";
/// The subscription cannot carry the action.
pub(crate) const NOT_CONNECTED: &str = "Reconnect to the host before requesting a move.";
/// One schedule per review; the host refuses a second one anyway.
pub(crate) const ALREADY_SCHEDULED: &str =
    "A move request is already in flight. Check the conversation for its status.";
/// The inventory has not answered, so no destination has been offered.
pub(crate) const REFRESH_FIRST: &str = "Refresh destinations before scheduling a move.";
/// The destination an action names must be one the signed inventory offered.
pub(crate) const NOT_OFFERED: &str =
    "That destination is not available for this move. Refresh destinations.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    pub id: String,
    pub name: String,
    pub unavailable: Option<&'static str>,
    /// What a move would create on that host, in the source route's words.
    pub detail: String,
}

impl Destination {
    pub(crate) fn available(&self) -> bool {
        self.unavailable.is_none()
    }
}

/// One signed worker-host inventory: the destinations and the host's own
/// warning about the list, if it sent one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inventory {
    pub destinations: Vec<Destination>,
    pub warning: Option<String>,
}

/// Read the signed inventory into the review's destinations and warning.
pub(crate) fn read(inventory: &Value, route: &Route) -> Inventory {
    Inventory {
        destinations: destinations(inventory, route),
        warning: inventory["warning"]
            .as_str()
            .map(|warning| one_line(warning, 240))
            .filter(|warning| !warning.is_empty()),
    }
}

/// Read the signed inventory rows into the review's destination list.
///
/// The checks and their order match the browser (`moveDestinations`) and the
/// desktop picker (`destinations`), so the three name the same blocker.
pub(crate) fn destinations(inventory: &Value, route: &Route) -> Vec<Destination> {
    inventory["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["parent_host"] != true)
        .filter_map(|row| {
            let unavailable = match row["status"].as_str() {
                Some("online") if row["supports_session_moves"] != true => Some("OX update needed"),
                Some("online") if row["grant"]["may_accept_moves"] != true => Some(MOVES_OFF),
                Some("online") if !has_route(row, route) => Some("Runtime or account unavailable"),
                Some("online") => None,
                Some("access_denied") => Some("Host link denied"),
                Some("needs_update") => Some("OX update needed"),
                Some("busy") => Some("Temporarily unavailable"),
                _ => Some("Offline or unreachable"),
            };
            Some(Destination {
                id: row["host"]["id"].as_str()?.to_owned(),
                name: display_name(row["host"]["name"].as_str().unwrap_or("")),
                unavailable,
                detail: format!("New checkout · {}", route.label()),
            })
        })
        .collect()
}

fn has_route(row: &Value, route: &Route) -> bool {
    row["routes"].as_array().is_some_and(|routes| {
        routes.iter().any(|choice| {
            serde_json::from_value::<Route>(choice.clone()).is_ok_and(|choice| &choice == route)
        })
    })
}

/// Show a host's own signed name on one printable line.
///
/// The name is remote text. Control characters, line breaks and bidi overrides
/// become spaces, runs of whitespace collapse, and an unusable name gets a
/// local label rather than an empty row or text that could reorder or
/// masquerade as another part of the screen.
pub(crate) fn display_name(raw: &str) -> String {
    let name = one_line(raw, 80);
    if name.is_empty() {
        "Unnamed host".into()
    } else {
        name
    }
}

/// One printable, whitespace-collapsed, bounded line from remote text.
fn one_line(raw: &str, limit: usize) -> String {
    let printable: String = raw
        .chars()
        .map(|c| if printable(c) { c } else { ' ' })
        .collect();
    printable
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn printable(c: char) -> bool {
    !(c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        ))
}

/// One sentence about the destinations, or none when at least one is ready.
pub(crate) fn guidance(destinations: &[Destination]) -> Option<String> {
    if destinations.is_empty() {
        return Some(NO_HOSTS.into());
    }
    if destinations.iter().any(Destination::available) {
        return None;
    }
    if destinations
        .iter()
        .all(|destination| destination.unavailable == Some("OX update needed"))
    {
        return Some(ALL_NEED_UPDATE.into());
    }
    if destinations
        .iter()
        .all(|destination| destination.unavailable == Some("Offline or unreachable"))
    {
        return Some(ALL_OFFLINE.into());
    }
    if let Some(blocked) = destinations
        .iter()
        .find(|destination| destination.unavailable == Some(MOVES_OFF))
    {
        return Some(format!(
            "On {}, open Settings → Worker links and choose Allow session moves.",
            blocked.name
        ));
    }
    Some(NONE_AVAILABLE.into())
}

/// The source and timing to show before the operator chooses a destination.
pub(crate) fn running_note(running: bool, source: &str) -> String {
    if running {
        format!("This turn will finish on {source}. Keep it on until OX confirms the move.")
    } else {
        format!("Keep {source} on until OX confirms the move.")
    }
}

/// Whether the source host already reports a move for this conversation.
///
/// The browser disables its move menu for the same span of phases, and the
/// host refuses a second pending move. A cancelled move leaves the session
/// free to schedule again.
pub(crate) fn move_in_flight(ready: bool, mark: Option<&Value>) -> bool {
    ready
        && mark
            .and_then(|mark| mark["phase"].as_str())
            .is_some_and(|phase| phase != "cancelled")
}

/// The status of the source conversation a review belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub runtime: ox_desk_core::runtime::Runtime,
    pub move_session: bool,
    pub session_moves: bool,
    pub owned: bool,
    pub parent: bool,
    pub worker: bool,
    pub native_live: bool,
    pub terminal: bool,
    pub open: bool,
    pub end: bool,
}

impl Source {
    /// Read the source from the host's signed session capabilities and row.
    ///
    /// `session_moves` is the host-wide capability from the subscription's
    /// Hello; the store's scope capabilities carry composer state, not this.
    pub(crate) fn read(
        store: &Store,
        thread: &str,
        parent: bool,
        worker: bool,
        route: &Route,
        session_moves: bool,
    ) -> Self {
        Self {
            runtime: route.runtime,
            move_session: store.has_capability(thread, "move_session"),
            session_moves,
            owned: store.transcript(thread).is_some(),
            parent,
            worker,
            native_live: store.is_native_live(thread),
            terminal: store.in_terminal(thread),
            open: store.has_capability(thread, "open"),
            end: store.can_end_session(thread),
        }
    }
}

/// Whether this conversation may be offered in the move review.
///
/// This mirrors the browser's `supported` check: the host's per-session
/// `move_session` grant is enough by itself; otherwise the host-wide
/// `session_moves` capability plus an owned Codex or Claude lead that is not
/// live in a terminal or the stock client, and Claude also needs `end`.
pub(crate) fn eligible(source: &Source) -> bool {
    source.move_session
        || (source.session_moves
            && source.runtime.supports_session_moves()
            && source.owned
            && !source.parent
            && !source.worker
            && !source.native_live
            && !source.terminal
            && source.open
            && (source.runtime != ox_desk_core::runtime::Runtime::Claude || source.end))
}

/// The source host's answer to the one move this review sent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Reply {
    /// The source host accepted the action. What the move is doing is its
    /// progress, not this frame.
    Accepted,
    /// The source host refused and scheduled nothing.
    Refused(String),
}

/// Read the reply to this exact request on the same signed subscription.
///
/// The host answers a `Client::Act` with the key it was given, so a frame for
/// another request is not taken as this move's answer. An error without a key
/// belongs to the scope, not to this move.
pub(crate) fn reply(request: &str, event: &LinkEvent) -> Option<Reply> {
    let LinkEvent::Host(frame) = event else {
        return None;
    };
    match frame.as_ref() {
        Server::Ack { id } if id == request => Some(Reply::Accepted),
        Server::Error {
            id: Some(id),
            message,
        } if id == request => Some(Reply::Refused(message.clone())),
        _ => None,
    }
}

/// The state of one open review.
///
/// It binds to the exact conversation it opened on and to a generation that
/// only the latest request owns. A reply from a review that was closed or
/// reopened is dropped instead of shown against the new conversation. The
/// review also keeps the one move it handed to the host, so a second tap
/// cannot schedule another and the screen can tell the host's progress for
/// this operation from progress for an earlier move.
#[derive(Default)]
pub(crate) struct Review {
    binding: Option<Binding>,
    result: Option<Result<Inventory, String>>,
    generation: u64,
    loading: bool,
    /// The operation id of the move this review has handed to the host.
    scheduled: Option<String>,
    /// The signed reply id of that action on this subscription.
    request: Option<String>,
    /// Why this review will not schedule, kept beside the destination list.
    refusal: Option<String>,
}

impl Review {
    pub(crate) fn binding(&self) -> Option<&Binding> {
        self.binding.as_ref()
    }

    pub(crate) fn result(&self) -> Option<&Result<Inventory, String>> {
        self.result.as_ref()
    }

    /// The operation this review scheduled, until the review is closed,
    /// reopened or the connection refused to take it.
    pub(crate) fn scheduled(&self) -> Option<&str> {
        self.scheduled.as_deref()
    }

    /// The id of the host's signed reply to that action.
    pub(crate) fn request_id(&self) -> Option<&str> {
        self.request.as_deref()
    }

    pub(crate) fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn clear_refusal(&mut self) {
        self.refusal = None;
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn clear_error(&mut self) {
        if matches!(self.result, Some(Err(_))) {
            self.result = None;
        }
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn clear_warning(&mut self) {
        if let Some(Ok(inventory)) = self.result.as_mut() {
            inventory.warning = None;
        }
    }

    /// A request is out and has not answered yet.
    pub(crate) fn loading(&self) -> bool {
        self.loading
    }

    /// Open a review for this exact conversation and forget an earlier answer.
    pub(crate) fn open(&mut self, binding: Binding) {
        self.generation = self.generation.wrapping_add(1);
        self.binding = Some(binding);
        self.result = None;
        self.loading = false;
        self.scheduled = None;
        self.request = None;
        self.refusal = None;
    }

    /// Close the review. Any request already out no longer owns the screen.
    pub(crate) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.binding = None;
        self.result = None;
        self.loading = false;
        self.scheduled = None;
        self.request = None;
        self.refusal = None;
    }

    /// Claim the next reply. Returns `None` when no review is open.
    pub(crate) fn request(&mut self) -> Option<u64> {
        self.binding.as_ref()?;
        self.generation = self.generation.wrapping_add(1);
        self.loading = true;
        self.refusal = None;
        Some(self.generation)
    }

    /// Take a reply only if it belongs to the latest request for a review that
    /// still describes the current scope, thread and paired host.
    pub(crate) fn apply(
        &mut self,
        generation: u64,
        current: bool,
        result: Result<Inventory, String>,
    ) -> bool {
        if self.generation != generation || !current || self.binding.is_none() {
            return false;
        }
        self.loading = false;
        self.result = Some(result);
        true
    }

    /// Record a local refusal without asking the host.
    pub(crate) fn refuse(&mut self, message: String) {
        if self.binding.is_some() {
            self.loading = false;
            self.result = Some(Err(message));
        }
    }

    /// Keep a refusal beside the destinations instead of replacing them.
    pub(crate) fn refuse_schedule(&mut self, message: String) {
        self.refusal = Some(message);
    }

    /// Build a move to the reviewed destination, with a fresh operation id and
    /// whether it should wait for the current turn.
    ///
    /// `current` says the phone still shows this review's scope, thread and
    /// paired host; `connected` says the subscription is ready. A second call
    /// before the review reopens, or a destination the signed inventory did
    /// not offer, returns a message and schedules nothing.
    pub(crate) fn schedule(
        &mut self,
        current: bool,
        connected: bool,
        destination: &str,
        after_turn: bool,
    ) -> Result<MoveSession, String> {
        let Some(binding) = self.binding.as_ref() else {
            return Err(STALE_REVIEW.into());
        };
        if !current {
            return Err(STALE_REVIEW.into());
        }
        if !connected {
            return Err(NOT_CONNECTED.into());
        }
        if self.scheduled.is_some() {
            return Err(ALREADY_SCHEDULED.into());
        }
        let Some(Ok(inventory)) = self.result.as_ref() else {
            return Err(REFRESH_FIRST.into());
        };
        if !inventory
            .destinations
            .iter()
            .any(|candidate| candidate.id == destination && candidate.available())
        {
            return Err(NOT_OFFERED.into());
        }
        let operation = Uuid::new_v4().to_string();
        self.scheduled = Some(operation.clone());
        self.request = None;
        self.refusal = None;
        Ok(MoveSession {
            thread: binding.thread.clone(),
            destination: destination.to_owned(),
            operation,
            after_turn,
        })
    }

    /// Forget a schedule the connection never took, so the person can tap
    /// again. A written action is kept: the host may already be queuing it.
    pub(crate) fn release_schedule(&mut self) {
        self.scheduled = None;
        self.request = None;
    }

    /// Remember the id of the signed reply the written action expects.
    pub(crate) fn sent(&mut self, request: String) {
        if self.scheduled.is_some() {
            self.request = Some(request);
        }
    }

    /// Take the source host's answer to this move.
    ///
    /// An acceptance changes nothing here: the move exists only once the
    /// host's progress names it. A refusal means nothing was scheduled, so
    /// the review keeps the host's reason and may be tapped again.
    pub(crate) fn finish(&mut self, reply: Reply) -> bool {
        if self.scheduled.is_none() {
            return false;
        }
        match reply {
            Reply::Accepted => false,
            Reply::Refused(message) => {
                self.release_schedule();
                self.refusal = Some(message);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::Binding;
    use ox_desk_core::{actions::Action, host_protocol::Scope, runtime::Runtime};
    use serde_json::json;
    use std::path::PathBuf;

    fn route() -> Route {
        Route::CODEX_SUBSCRIPTION
    }

    fn row(id: &str, name: &str) -> Value {
        json!({
            "host": {"id": id, "name": name},
            "parent_host": false,
            "status": "online",
            "supports_session_moves": true,
            "grant": {"may_accept_moves": true},
            "routes": [route()],
        })
    }

    fn inventory(rows: Vec<Value>) -> Value {
        json!({"hosts": rows})
    }

    fn binding(thread: &str) -> Binding {
        Binding {
            scope: Scope {
                project: PathBuf::from("/project"),
                route: route(),
            },
            thread: thread.into(),
            origin: "https://host.example".into(),
        }
    }

    #[test]
    fn only_linked_non_parent_hosts_are_destinations() {
        let parent = json!({"host": {"id": "self", "name": "This host"}, "parent_host": true});
        let mut second = row("second", "Studio");
        second["host"]["name"] = json!("  ");
        let found = destinations(
            &inventory(vec![parent, row("first", "Laptop"), second]),
            &route(),
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].id, "first");
        assert_eq!(found[0].name, "Laptop");
        assert_eq!(found[0].unavailable, None);
        assert_eq!(found[0].detail, "New checkout · ChatGPT subscription");
        assert_eq!(found[1].name, "Unnamed host");
    }

    #[test]
    fn availability_uses_the_browser_scope_checks() {
        let cases: Vec<(Value, Option<&str>)> = vec![
            (row("online", "Online"), None),
            (
                {
                    let mut value = row("update", "Update");
                    value["supports_session_moves"] = json!(false);
                    value
                },
                Some("OX update needed"),
            ),
            (
                {
                    let mut value = row("grant", "Grant");
                    value["grant"]["may_accept_moves"] = json!(false);
                    value
                },
                Some(MOVES_OFF),
            ),
            (
                {
                    let mut value = row("route", "Route");
                    value["routes"] = json!([Runtime::Claude.route(None)]);
                    value
                },
                Some("Runtime or account unavailable"),
            ),
            (
                {
                    let mut value = row("denied", "Denied");
                    value["status"] = json!("access_denied");
                    value
                },
                Some("Host link denied"),
            ),
            (
                {
                    let mut value = row("needs", "Needs");
                    value["status"] = json!("needs_update");
                    value
                },
                Some("OX update needed"),
            ),
            (
                {
                    let mut value = row("busy", "Busy");
                    value["status"] = json!("busy");
                    value
                },
                Some("Temporarily unavailable"),
            ),
            (
                {
                    let mut value = row("offline", "Offline");
                    value["status"] = json!("unavailable");
                    value
                },
                Some("Offline or unreachable"),
            ),
        ];
        for (value, expected) in cases {
            let found = destinations(&inventory(vec![value.clone()]), &route());
            assert_eq!(found[0].unavailable, expected, "{value}");
        }
    }

    #[test]
    fn a_host_without_an_id_or_name_field_is_skipped_not_guessed() {
        let mut value = row("missing", "Missing");
        value["host"] = json!({"name": "No id"});
        assert!(destinations(&inventory(vec![value]), &route()).is_empty());
    }

    #[test]
    fn display_names_stay_on_one_bounded_line() {
        assert_eq!(display_name("  Studio\tMac \n"), "Studio Mac");
        assert_eq!(display_name("\u{202e}evil\u{0000}"), "evil");
        assert_eq!(display_name("a\u{2066}b\u{2069}c"), "a b c");
        assert_eq!(display_name(""), "Unnamed host");
        assert_eq!(display_name("   \n\t"), "Unnamed host");
        assert_eq!(display_name(&"x".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn empty_and_unavailable_lists_explain_the_one_next_step() {
        assert_eq!(guidance(&[]).as_deref(), Some(NO_HOSTS));

        let one = |value: Value| destinations(&inventory(vec![value]), &route());
        let mut all_update = row("a", "A");
        all_update["supports_session_moves"] = json!(false);
        let mut all_update_b = row("b", "B");
        all_update_b["status"] = json!("needs_update");
        assert_eq!(
            guidance(
                &one(all_update)
                    .into_iter()
                    .chain(one(all_update_b))
                    .collect::<Vec<_>>()
            )
            .as_deref(),
            Some(ALL_NEED_UPDATE)
        );

        let mut offline = row("a", "A");
        offline["status"] = json!("unavailable");
        assert_eq!(guidance(&one(offline)).as_deref(), Some(ALL_OFFLINE));

        let mut blocked = row("a", "A");
        blocked["grant"]["may_accept_moves"] = json!(false);
        assert_eq!(
            guidance(&one(blocked)).as_deref(),
            Some("On A, open Settings → Worker links and choose Allow session moves.")
        );

        let mut mixed_offline = row("a", "A");
        mixed_offline["status"] = json!("unavailable");
        let mut mixed_update = row("b", "B");
        mixed_update["supports_session_moves"] = json!(false);
        assert_eq!(
            guidance(
                &one(mixed_offline)
                    .into_iter()
                    .chain(one(mixed_update))
                    .collect::<Vec<_>>()
            )
            .as_deref(),
            Some(NONE_AVAILABLE)
        );

        assert_eq!(guidance(&one(row("a", "A"))), None);
    }

    #[test]
    fn a_host_warning_is_kept_on_one_line() {
        let value = json!({
            "hosts": [],
            "warning": "  The saved worker\nhost list could not be read.  ",
        });
        let inventory = read(&value, &route());
        assert!(inventory.destinations.is_empty());
        assert_eq!(
            inventory.warning.as_deref(),
            Some("The saved worker host list could not be read.")
        );
        assert_eq!(read(&json!({"hosts": []}), &route()).warning, None);
    }

    #[test]
    fn eligibility_matches_the_browser_fallback() {
        let base = Source {
            runtime: Runtime::Codex,
            move_session: false,
            session_moves: true,
            owned: true,
            parent: false,
            worker: false,
            native_live: false,
            terminal: false,
            open: true,
            end: false,
        };
        assert!(eligible(&base));
        assert!(eligible(&Source {
            move_session: true,
            session_moves: false,
            owned: false,
            ..base
        }));
        for source in [
            Source {
                session_moves: false,
                ..base
            },
            Source {
                owned: false,
                ..base
            },
            Source {
                parent: true,
                ..base
            },
            Source {
                worker: true,
                ..base
            },
            Source {
                native_live: true,
                ..base
            },
            Source {
                terminal: true,
                ..base
            },
            Source {
                open: false,
                ..base
            },
            Source {
                runtime: Runtime::Antigravity,
                ..base
            },
        ] {
            assert!(!eligible(&source), "{source:?}");
        }
        let claude = Source {
            runtime: Runtime::Claude,
            ..base
        };
        assert!(!eligible(&claude), "Claude needs end");
        assert!(eligible(&Source {
            end: true,
            ..claude
        }));
    }

    #[test]
    fn a_late_reply_for_a_replaced_review_is_dropped() {
        let mut review = Review::default();
        review.open(binding("first"));
        let old = review.request().unwrap();
        assert!(review.loading());

        review.open(binding("second"));
        assert!(!review.loading());
        assert!(
            !review.apply(old, true, Ok(Inventory::default())),
            "the first review's reply"
        );

        let fresh = review.request().unwrap();
        assert!(review.loading());
        assert!(
            !review.apply(fresh, false, Ok(Inventory::default())),
            "changed thread"
        );
        assert!(
            review.loading(),
            "a refused reply does not clear the latest request"
        );
        assert!(
            review.apply(fresh, true, Err("no".into())),
            "the fresh review"
        );
        assert!(!review.loading());
        review.close();
        assert!(
            !review.apply(fresh, true, Ok(Inventory::default())),
            "after close"
        );
    }

    #[test]
    fn the_running_note_names_the_source_and_never_promises_a_move() {
        let running = running_note(true, "Laptop");
        assert!(running.contains("will finish on Laptop"));
        assert!(running.contains("until OX confirms"));
        let idle = running_note(false, "Laptop");
        assert!(idle.contains("Keep Laptop on"));
        assert!(idle.contains("until OX confirms"));
        assert!(!running.to_lowercase().contains("move to"));
    }

    #[test]
    fn a_move_the_host_already_reports_is_not_scheduled_again() {
        let ready = |phase: &str| json!({"id": "operation", "phase": phase});
        assert!(move_in_flight(true, Some(&ready("waiting"))));
        assert!(move_in_flight(true, Some(&ready("preparing"))));
        assert!(move_in_flight(true, Some(&ready("failed"))));
        assert!(!move_in_flight(true, Some(&ready("cancelled"))));
        assert!(!move_in_flight(true, None));
        assert!(!move_in_flight(true, Some(&json!({"phase": 7}))));
        assert!(
            !move_in_flight(false, Some(&ready("waiting"))),
            "a mark from a connection that is not ready is not live"
        );
    }

    #[test]
    fn the_source_is_read_from_the_signed_session_and_scope() {
        use ox_desk_core::{
            host_protocol::{Change, Cursor, Scope, Server, SessionView},
            links::LinkEvent,
            store::Profile,
        };
        let scope = Scope {
            project: PathBuf::from("/project"),
            route: route(),
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| panic!("the destination review sends no action"),
        );
        store.apply(LinkEvent::Host(Box::new(Server::Delta {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 0,
            },
            scope: scope.clone(),
            changes: vec![
                Change::State {
                    connection: "ready".into(),
                    capabilities: vec!["session_moves".into(), "worker_placement".into()],
                    detail: json!({}),
                },
                Change::Session {
                    session: SessionView {
                        id: "thread".into(),
                        title: "Thread".into(),
                        parent: None,
                        status: "idle".into(),
                        updated_at: 0,
                        capabilities: vec!["open".into(), "move_session".into()],
                        detail: json!({"row": {
                            "id": "thread",
                            "cwd": "/project",
                            "modelProvider": "openai",
                        }}),
                    },
                },
            ],
        })));
        let source = Source::read(&store, "thread", false, false, &route(), true);
        assert!(source.move_session);
        assert!(source.session_moves);
        assert!(source.open);
        assert!(!source.parent);
        assert!(!source.worker);
        assert!(!source.native_live);
        assert!(!source.terminal);
        assert!(eligible(&source));
    }

    #[test]
    fn a_local_refusal_only_records_while_a_review_is_open() {
        let mut review = Review::default();
        review.refuse("no".into());
        assert!(review.result().is_none());
        review.open(binding("thread"));
        assert_eq!(
            review.binding().map(|binding| binding.thread.as_str()),
            Some("thread")
        );
        review.refuse("no".into());
        assert_eq!(review.result(), Some(&Err("no".to_string())));
    }

    #[test]
    fn a_schedule_refusal_stays_beside_the_destinations() {
        let mut review = opened(vec![row("first", "Studio")]);
        review.refuse_schedule(NOT_OFFERED.into());
        assert_eq!(review.refusal(), Some(NOT_OFFERED));
        assert!(
            matches!(review.result(), Some(Ok(_))),
            "the destination list is not replaced by the refusal"
        );
        let generation = review.request().expect("asking again");
        assert!(review.apply(generation, true, Ok(Inventory::default())));
        assert!(
            review.refusal().is_none(),
            "a fresh answer clears the older refusal"
        );
    }

    /// One open review whose signed inventory answered with these rows.
    fn opened(rows: Vec<Value>) -> Review {
        let mut review = Review::default();
        review.open(binding("thread"));
        let generation = review.request().expect("the review is open");
        assert!(review.apply(generation, true, Ok(read(&inventory(rows), &route())),));
        review
    }

    #[test]
    fn a_deliberate_schedule_is_the_typed_move_the_browser_sends() {
        let mut review = opened(vec![row("first", "Studio")]);
        let session = review
            .schedule(true, true, "first", true)
            .expect("an available destination");
        assert_eq!(session.thread, "thread");
        assert_eq!(session.destination, "first");
        assert!(
            session.after_turn,
            "the source host waits for the running turn"
        );
        Uuid::parse_str(&session.operation).expect("the host parses operation ids as UUIDs");
        let typed = serde_json::to_value(Action::MoveSession(session.clone())).unwrap();
        assert_eq!(
            typed,
            json!({"move_session": {
                "thread": "thread",
                "destination": "first",
                "operation": session.operation.clone(),
                "after_turn": true,
            }})
        );
        assert!(matches!(
            serde_json::from_value::<Action>(typed).unwrap(),
            Action::MoveSession(move_session)
                if move_session.thread == "thread"
                    && move_session.destination == "first"
                    && move_session.operation == session.operation
                    && move_session.after_turn
        ));
    }

    #[test]
    fn an_idle_move_requests_the_reviewed_destination_without_waiting_for_a_turn() {
        let mut review = opened(vec![row("first", "Studio")]);
        let session = review
            .schedule(true, true, "first", false)
            .expect("an available destination");
        assert_eq!(session.thread, "thread");
        assert_eq!(session.destination, "first");
        assert!(!session.after_turn);
        assert_eq!(review.scheduled(), Some(session.operation.as_str()));
        assert!(review.schedule(true, true, "first", false).is_err());
    }

    #[test]
    fn a_second_tap_schedules_nothing() {
        let mut review = opened(vec![row("first", "Studio")]);
        let first = review
            .schedule(true, true, "first", true)
            .expect("the first tap");
        assert_eq!(review.scheduled(), Some(first.operation.as_str()));
        assert_eq!(
            review.schedule(true, true, "first", true).unwrap_err(),
            ALREADY_SCHEDULED
        );
        assert_eq!(
            review.scheduled(),
            Some(first.operation.as_str()),
            "the first schedule is still the one the host has"
        );
    }

    #[test]
    fn a_stale_review_or_dead_connection_schedules_nothing() {
        for (current, connected, expected) in
            [(false, true, STALE_REVIEW), (true, false, NOT_CONNECTED)]
        {
            let mut review = opened(vec![row("first", "Studio")]);
            let error = review
                .schedule(current, connected, "first", true)
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(
                review.scheduled().is_none(),
                "a refused send leaves nothing to confirm"
            );
        }
        let mut closed = opened(vec![row("first", "Studio")]);
        closed.close();
        assert_eq!(
            closed.schedule(true, true, "first", true).unwrap_err(),
            STALE_REVIEW
        );
    }

    #[test]
    fn only_a_destination_the_signed_inventory_offered_is_scheduled() {
        let mut blocked = row("blocked", "Blocked");
        blocked["grant"]["may_accept_moves"] = json!(false);
        for destination in ["unknown", "blocked"] {
            let mut review = opened(vec![row("first", "Studio"), blocked.clone()]);
            assert_eq!(
                review.schedule(true, true, destination, true).unwrap_err(),
                NOT_OFFERED,
                "{destination}"
            );
            assert!(review.scheduled().is_none());
        }
        let mut review = Review::default();
        review.open(binding("thread"));
        assert_eq!(
            review.schedule(true, true, "first", true).unwrap_err(),
            REFRESH_FIRST,
            "no inventory has answered"
        );
    }

    #[test]
    fn a_connection_that_refused_the_action_leaves_the_review_able_to_send_again() {
        let mut review = opened(vec![row("first", "Studio")]);
        let first = review
            .schedule(true, true, "first", true)
            .expect("the first tap");
        review.release_schedule();
        assert!(review.scheduled().is_none());
        let second = review
            .schedule(true, true, "first", true)
            .expect("the retry after a refused connection");
        assert_ne!(
            first.operation, second.operation,
            "every attempt is its own operation"
        );
    }

    #[test]
    fn one_deliberate_tap_writes_one_move_action() {
        use ox_desk_core::store::Profile;
        use std::sync::{Arc, Mutex};

        let sent = Arc::new(Mutex::new(Vec::<Action>::new()));
        let sink = sent.clone();
        let mut store = Store::remote_client(
            Profile {
                project: PathBuf::from("/project"),
                route: route(),
                provider: String::new(),
            },
            move |action, approval| {
                assert!(
                    approval.is_none(),
                    "a session move carries no approval token"
                );
                sink.lock().unwrap().push(action);
                Ok("mobile-1".into())
            },
        );
        let mut review = opened(vec![row("first", "Studio")]);
        let session = review.schedule(true, true, "first", true).expect("the tap");
        store
            .dispatch(Action::MoveSession(session.clone()))
            .unwrap();
        assert!(
            review.schedule(true, true, "first", true).is_err(),
            "a second tap while the first is out"
        );

        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "one tap wrote one action");
        assert_eq!(
            serde_json::to_value(&sent[0]).unwrap(),
            json!({"move_session": {
                "thread": "thread",
                "destination": "first",
                "operation": session.operation,
                "after_turn": true,
            }})
        );
    }

    #[test]
    fn only_this_moves_own_reply_settles_the_schedule() {
        let event = |frame: Server| LinkEvent::Host(Box::new(frame));
        let ack = event(Server::Ack {
            id: "mobile-7".into(),
        });
        assert_eq!(
            reply("mobile-6", &ack),
            None,
            "another request's acknowledgement"
        );
        assert_eq!(reply("mobile-7", &ack), Some(Reply::Accepted));
        assert_eq!(
            reply(
                "mobile-7",
                &event(Server::Error {
                    id: None,
                    message: "the project closed".into(),
                })
            ),
            None,
            "an error without this request's key belongs to the scope"
        );
        assert_eq!(
            reply(
                "mobile-7",
                &event(Server::Error {
                    id: Some("mobile-8".into()),
                    message: "another request".into(),
                })
            ),
            None
        );

        let mut review = opened(vec![row("first", "Studio")]);
        let session = review.schedule(true, true, "first", true).expect("the tap");
        review.sent("mobile-7".into());
        assert_eq!(review.request_id(), Some("mobile-7"));
        assert!(
            !review.finish(Reply::Accepted),
            "an acknowledgement is not the move"
        );
        assert_eq!(
            review.scheduled(),
            Some(session.operation.as_str()),
            "the host's progress still has to name this operation"
        );

        let refused = reply(
            "mobile-7",
            &event(Server::Error {
                id: Some("mobile-7".into()),
                message: "This session already has an active move.".into(),
            }),
        )
        .expect("this move's refusal");
        assert!(review.finish(refused));
        assert!(
            review.scheduled().is_none(),
            "a refused action scheduled nothing"
        );
        assert_eq!(
            review.refusal(),
            Some("This session already has an active move.")
        );
        assert_eq!(review.request_id(), None);
        assert!(
            !review.finish(Reply::Refused("late".into())),
            "a reply with no schedule out settles nothing"
        );
        assert_eq!(
            review.refusal(),
            Some("This session already has an active move."),
            "a late reply does not replace the host's reason"
        );
    }

    #[test]
    fn the_schedule_copy_names_the_turn_and_never_claims_the_move_happened() {
        assert!(MOVE_EFFECT.contains("conversation and working files"));
        assert!(WAITING_CONFIRM.contains("Waiting for the source host"));
        assert!(OLDER_HOST.contains("Update OX"));
        for text in [MOVE_EFFECT, WAITING_CONFIRM, RECONNECT_STATUS, ALSO_MOVING] {
            let lower = text.to_lowercase();
            for claim in ["submit", "move now", "start move", "is ready", "has moved"] {
                assert!(!lower.contains(claim), "{text}");
            }
        }
    }
}
