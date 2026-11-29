//! Read-only move destinations for the opened conversation.
//!
//! The review reads the same authenticated `Client::WorkerHosts` inventory the
//! browser's move controls read, and applies the same scope checks: drop the
//! parent host, and accept only a linked host that is online, supports session
//! moves, accepts them, and runs the conversation's exact route. It sends no
//! action, changes no grant, and never queues a move.
//!
//! The screen is deliberately a review. The browser's Submit is a move action;
//! this slice has no equivalent, so the UI names what it does instead.

use crate::handoff::Binding;
use ox_desk_core::{runtime::Route, store::Store};
use serde_json::Value;

/// Sent when the host predates the worker inventory this review needs.
pub(crate) const OLDER_HOST: &str =
    "This host does not list move destinations. Update OX on the host, then try again.";
/// No linked host at all.
pub(crate) const NO_HOSTS: &str = "Link a host before moving this session.";
/// Linked hosts exist, none can take moves right now.
pub(crate) const NONE_AVAILABLE: &str = "No connected host can receive this session right now.";
/// Every linked host predates session moves.
pub(crate) const ALL_NEED_UPDATE: &str =
    "Update OX on every linked host before it can accept a move.";
/// Every linked host is down.
pub(crate) const ALL_OFFLINE: &str =
    "No linked host is online right now. Start OX on a host and refresh.";
/// The review's own promise to the person reading it.
pub(crate) const REVIEW_ONLY: &str = "Review only. This screen does not move the conversation.";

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
                Some("online") if row["grant"]["may_accept_moves"] != true => {
                    Some("Accept session moves is off")
                }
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
        .find(|destination| destination.unavailable == Some("Accept session moves is off"))
    {
        return Some(format!(
            "On {}, enable Accept session moves in Worker host links.",
            blocked.name
        ));
    }
    Some(NONE_AVAILABLE.into())
}

/// The source's running state, in the same words the browser uses.
pub(crate) fn running_note(running: bool, source: &str) -> String {
    if running {
        format!("This turn is still running on {source}. A move would wait for it to finish.")
    } else {
        format!("No turn is running on {source}. A move would start right away.")
    }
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

/// The state of one open review.
///
/// It binds to the exact conversation it opened on and to a generation that
/// only the latest request owns. A reply from a review that was closed or
/// reopened is dropped instead of shown against the new conversation.
#[derive(Default)]
pub(crate) struct Review {
    binding: Option<Binding>,
    result: Option<Result<Inventory, String>>,
    generation: u64,
    loading: bool,
}

impl Review {
    pub(crate) fn binding(&self) -> Option<&Binding> {
        self.binding.as_ref()
    }

    pub(crate) fn result(&self) -> Option<&Result<Inventory, String>> {
        self.result.as_ref()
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
    }

    /// Close the review. Any request already out no longer owns the screen.
    pub(crate) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.binding = None;
        self.result = None;
        self.loading = false;
    }

    /// Claim the next reply. Returns `None` when no review is open.
    pub(crate) fn request(&mut self) -> Option<u64> {
        self.binding.as_ref()?;
        self.generation = self.generation.wrapping_add(1);
        self.loading = true;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::Binding;
    use ox_desk_core::{host_protocol::Scope, runtime::Runtime};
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
                Some("Accept session moves is off"),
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
            Some("On A, enable Accept session moves in Worker host links.")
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
        assert!(running.contains("still running on Laptop"));
        assert!(running.contains("wait for it to finish"));
        let idle = running_note(false, "Laptop");
        assert!(idle.contains("No turn is running on Laptop"));
        assert!(!running.to_lowercase().contains("move to"));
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
    fn the_review_copy_is_explicit_and_has_no_move_action() {
        assert!(REVIEW_ONLY.contains("Review only"));
        assert!(OLDER_HOST.contains("Update OX"));
        for text in [
            REVIEW_ONLY,
            OLDER_HOST,
            NO_HOSTS,
            NONE_AVAILABLE,
            ALL_NEED_UPDATE,
            ALL_OFFLINE,
        ] {
            let lower = text.to_lowercase();
            for action in ["submit", "move now", "start move"] {
                assert!(!lower.contains(action), "{text}");
            }
        }
    }
}
