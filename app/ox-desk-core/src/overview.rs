//! Select the rows of the All hosts overview from every paired host's sessions.
//!
//! OX Mobile's Home and OX Desktop's sidebar both offer an All hosts scope. It
//! shows three kinds of rows and nothing else: one band of threads that need
//! the operator, from any host; then, per host, the threads running now; and
//! the threads that went idle recently, newest first and capped per host.
//! Everything older stays behind that host's full activity link.
//!
//! Both apps call [`select`] so they cannot disagree on what is listed or in
//! which order. The module is generic over the caller's host key `H` and
//! session key `K`, and [`select`] has no GPUI, protocol or I/O dependency. The caller
//! resolves lineage first: it passes each top-level conversation with its
//! workers rolled up, and marks a worker whose lead is unavailable as
//! detached.
//!
//! Rows must not reshuffle while sessions stream updates. The band of
//! threads that need the operator and each host's live rows keep the caller's
//! order; only the recently idle rows are sorted, by time. A row moves only
//! when its state changes.
//!
//! [`choices`] reads and saves a device's own choices for the overview.
//! [`order`] puts hosts in the order the operator chose.

pub mod choices;
pub mod order;

/// What a top-level conversation is doing, after its workers are rolled up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// It, or one of its workers, waits on an approval or a question.
    NeedsYou,
    /// It, or one of its workers, is running now.
    Live,
    /// Nothing is running and nothing waits.
    Idle,
}

/// One top-level conversation on a host.
///
/// The caller rolls a lead's workers into it: a waiting worker makes the lead
/// [`State::NeedsYou`], a running worker makes it [`State::Live`], and
/// `updated_at` is the family's latest activity in epoch seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session<K> {
    pub key: K,
    pub state: State,
    /// Latest activity, epoch seconds.
    pub updated_at: i64,
    /// A worker whose lead is unavailable. It is listed only when it needs
    /// the operator; otherwise it is counted in [`Group::other_workers`].
    pub detached_worker: bool,
}

/// One paired host and its top-level conversations, in the caller's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host<H, K> {
    pub host: H,
    /// Whether the host is reachable now. An offline host still yields a
    /// group; its sessions are the ones the client saved.
    pub online: bool,
    pub sessions: Vec<Session<K>>,
}

/// How much idle history each host group shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Idle threads updated at most this many seconds ago are recent.
    pub idle_window_secs: i64,
    /// At most this many recent idle threads per host. Zero shows none.
    pub idle_per_host: usize,
}

/// The idle window offered in Settings by default: 24 hours.
pub const DEFAULT_IDLE_WINDOW_SECS: i64 = 24 * HOUR;
/// The idle rows per host offered in Settings by default.
pub const DEFAULT_IDLE_PER_HOST: usize = 3;

const HOUR: i64 = 60 * 60;

/// The idle windows both apps offer in Settings, in seconds with their label.
pub const IDLE_WINDOWS: &[(i64, &str)] = &[
    (HOUR, "1 hour"),
    (8 * HOUR, "8 hours"),
    (24 * HOUR, "24 hours"),
    (3 * 24 * HOUR, "3 days"),
    (7 * 24 * HOUR, "7 days"),
];

/// The idle rows per host both apps offer in Settings.
pub const IDLE_ROWS: &[usize] = &[0, 3, 5, 10];

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle_window_secs: DEFAULT_IDLE_WINDOW_SECS,
            idle_per_host: DEFAULT_IDLE_PER_HOST,
        }
    }
}

impl Limits {
    /// Read persisted settings. Each value that is missing or is not one of
    /// [`IDLE_WINDOWS`] or [`IDLE_ROWS`] falls back to its default on its
    /// own, so a value written by an older or newer client never breaks the
    /// overview.
    pub fn from_persisted(idle_window_secs: Option<i64>, idle_per_host: Option<i64>) -> Self {
        let default = Self::default();
        let idle_window_secs = idle_window_secs
            .filter(|secs| IDLE_WINDOWS.iter().any(|(choice, _)| choice == secs))
            .unwrap_or(default.idle_window_secs);
        let idle_per_host = idle_per_host
            .and_then(|rows| usize::try_from(rows).ok())
            .filter(|rows| IDLE_ROWS.contains(rows))
            .unwrap_or(default.idle_per_host);
        Self {
            idle_window_secs,
            idle_per_host,
        }
    }

    /// The Settings label of this idle window, when it is one of the choices.
    pub fn idle_window_label(&self) -> Option<&'static str> {
        IDLE_WINDOWS
            .iter()
            .find(|(secs, _)| *secs == self.idle_window_secs)
            .map(|(_, label)| *label)
    }
}

/// The rows of the All hosts overview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overview<H, K> {
    /// Every conversation that needs the operator, in host order and then
    /// the order each host gave. These rows appear in no host group.
    pub needs_you: Vec<(H, K)>,
    /// One group per input host, in the caller's order.
    pub hosts: Vec<Group<H, K>>,
}

/// One host's part of the overview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group<H, K> {
    pub host: H,
    pub online: bool,
    /// How many of this host's conversations are in the top band.
    pub needs_you: usize,
    /// Conversations running now, in the order the caller gave.
    pub live: Vec<K>,
    /// Recently idle conversations, newest first.
    pub recent: Vec<K>,
    /// Idle conversations left out by the window or the cap. The host's
    /// "All on <host>" link leads to them.
    pub older: usize,
    /// Detached workers that are not listed because they do not need the
    /// operator.
    pub other_workers: usize,
}

impl<H, K> Group<H, K> {
    /// Nothing of this host is listed: the group collapses to its header.
    pub fn quiet(&self) -> bool {
        self.needs_you == 0 && self.live.is_empty() && self.recent.is_empty()
    }
}

/// Select the overview's rows. See the module documentation for the rules.
///
/// `now` is the client's clock in epoch seconds. A session updated after
/// `now`, as clock skew between a phone and its host can report, counts as
/// recent.
pub fn select<H: Clone, K>(hosts: Vec<Host<H, K>>, now: i64, limits: Limits) -> Overview<H, K> {
    let mut needs_you = Vec::new();
    let mut groups = Vec::with_capacity(hosts.len());
    for Host {
        host,
        online,
        sessions,
    } in hosts
    {
        let mut group = Group {
            host,
            online,
            needs_you: 0,
            live: Vec::new(),
            recent: Vec::new(),
            older: 0,
            other_workers: 0,
        };
        let mut idle = Vec::new();
        for session in sessions {
            match session.state {
                State::NeedsYou => {
                    group.needs_you += 1;
                    needs_you.push((group.host.clone(), session.key));
                }
                _ if session.detached_worker => group.other_workers += 1,
                State::Live => group.live.push(session.key),
                State::Idle => {
                    if now.saturating_sub(session.updated_at) <= limits.idle_window_secs {
                        idle.push((session.updated_at, session.key));
                    } else {
                        group.older += 1;
                    }
                }
            }
        }
        // Stable: equal times keep the caller's order.
        idle.sort_by_key(|(updated_at, _)| std::cmp::Reverse(*updated_at));
        let shown = idle.len().min(limits.idle_per_host);
        group.older += idle.len() - shown;
        group.recent = idle.into_iter().take(shown).map(|(_, key)| key).collect();
        groups.push(group);
    }
    Overview {
        needs_you,
        hosts: groups,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 24 * HOUR;

    fn session(key: &'static str, state: State, updated_at: i64) -> Session<&'static str> {
        Session {
            key,
            state,
            updated_at,
            detached_worker: false,
        }
    }

    fn worker(key: &'static str, state: State, updated_at: i64) -> Session<&'static str> {
        Session {
            detached_worker: true,
            ..session(key, state, updated_at)
        }
    }

    fn host(
        name: &'static str,
        sessions: Vec<Session<&'static str>>,
    ) -> Host<&'static str, &'static str> {
        Host {
            host: name,
            online: true,
            sessions,
        }
    }

    fn pick(hosts: Vec<Host<&'static str, &'static str>>) -> Overview<&'static str, &'static str> {
        select(hosts, NOW, Limits::default())
    }

    #[test]
    fn needs_you_rows_are_only_in_the_top_band_in_host_then_input_order() {
        let overview = pick(vec![
            host(
                "laptop",
                vec![
                    session("b", State::NeedsYou, NOW - 10),
                    session("live", State::Live, NOW),
                    session("a", State::NeedsYou, NOW),
                ],
            ),
            host("server", vec![session("c", State::NeedsYou, NOW - 5)]),
        ]);
        assert_eq!(
            overview.needs_you,
            vec![("laptop", "b"), ("laptop", "a"), ("server", "c")]
        );
        let laptop = &overview.hosts[0];
        assert_eq!(laptop.needs_you, 2);
        assert_eq!(laptop.live, vec!["live"]);
        assert!(laptop.recent.is_empty());
        assert_eq!(laptop.older, 0);
        assert_eq!(overview.hosts[1].needs_you, 1);
        assert!(overview.hosts[1].live.is_empty());
        assert!(!overview.hosts[1].quiet());
    }

    #[test]
    fn live_order_ignores_updated_at() {
        let before = pick(vec![host(
            "h",
            vec![
                session("one", State::Live, NOW - 100),
                session("two", State::Live, NOW - 50),
                session("three", State::Live, NOW - 10),
            ],
        )]);
        let after = pick(vec![host(
            "h",
            vec![
                session("one", State::Live, NOW),
                session("two", State::Live, NOW - 500),
                session("three", State::Live, i64::MIN),
            ],
        )]);
        assert_eq!(before.hosts[0].live, vec!["one", "two", "three"]);
        assert_eq!(after.hosts[0].live, before.hosts[0].live);
    }

    #[test]
    fn a_row_moves_only_when_its_state_changes() {
        let sessions = |middle: State| {
            vec![
                session("one", State::Live, NOW),
                session("two", middle, NOW - 20),
                session("three", State::Live, NOW),
            ]
        };
        let live = pick(vec![host("h", sessions(State::Live))]);
        assert_eq!(live.hosts[0].live, vec!["one", "two", "three"]);
        let waiting = pick(vec![host("h", sessions(State::NeedsYou))]);
        assert_eq!(waiting.needs_you, vec![("h", "two")]);
        assert_eq!(waiting.hosts[0].live, vec!["one", "three"]);
        let idle = pick(vec![host("h", sessions(State::Idle))]);
        assert_eq!(idle.hosts[0].live, vec!["one", "three"]);
        assert_eq!(idle.hosts[0].recent, vec!["two"]);
    }

    #[test]
    fn recent_is_newest_first_and_ties_keep_input_order() {
        let overview = select(
            vec![host(
                "h",
                vec![
                    session("old", State::Idle, NOW - 300),
                    session("tie-a", State::Idle, NOW - 100),
                    session("new", State::Idle, NOW - 10),
                    session("tie-b", State::Idle, NOW - 100),
                ],
            )],
            NOW,
            Limits {
                idle_window_secs: DAY,
                idle_per_host: 10,
            },
        );
        assert_eq!(
            overview.hosts[0].recent,
            vec!["new", "tie-a", "tie-b", "old"]
        );
        assert_eq!(overview.hosts[0].older, 0);
    }

    #[test]
    fn the_window_includes_its_boundary() {
        let overview = pick(vec![host(
            "h",
            vec![
                session("edge", State::Idle, NOW - DAY),
                session("past", State::Idle, NOW - DAY - 1),
            ],
        )]);
        assert_eq!(overview.hosts[0].recent, vec!["edge"]);
        assert_eq!(overview.hosts[0].older, 1);
    }

    #[test]
    fn a_future_timestamp_is_recent_and_newest() {
        let overview = pick(vec![host(
            "h",
            vec![
                session("now", State::Idle, NOW),
                session("skewed", State::Idle, NOW + 3600),
                session("far", State::Idle, i64::MAX),
            ],
        )]);
        assert_eq!(overview.hosts[0].recent, vec!["far", "skewed", "now"]);
        assert_eq!(overview.hosts[0].older, 0);
    }

    #[test]
    fn extreme_times_do_not_panic() {
        let limits = Limits {
            idle_window_secs: i64::MAX,
            idle_per_host: 10,
        };
        let overview = select(
            vec![host(
                "h",
                vec![
                    session("min", State::Idle, i64::MIN),
                    session("max", State::Idle, i64::MAX),
                ],
            )],
            i64::MAX,
            limits,
        );
        assert_eq!(overview.hosts[0].recent, vec!["max", "min"]);
        let overview = select(
            vec![host(
                "h",
                vec![
                    session("min", State::Idle, i64::MIN),
                    session("max", State::Idle, i64::MAX),
                ],
            )],
            i64::MIN,
            Limits::default(),
        );
        assert_eq!(overview.hosts[0].recent, vec!["max", "min"]);
        let overview = select(
            vec![host("h", vec![session("min", State::Idle, i64::MIN)])],
            i64::MAX,
            Limits::default(),
        );
        assert!(overview.hosts[0].recent.is_empty());
        assert_eq!(overview.hosts[0].older, 1);
    }

    #[test]
    fn the_cap_keeps_the_newest_and_counts_the_rest_as_older() {
        let overview = pick(vec![host(
            "h",
            vec![
                session("1", State::Idle, NOW - 1),
                session("5", State::Idle, NOW - 5),
                session("2", State::Idle, NOW - 2),
                session("stale", State::Idle, NOW - 2 * DAY),
                session("4", State::Idle, NOW - 4),
                session("3", State::Idle, NOW - 3),
            ],
        )]);
        let group = &overview.hosts[0];
        assert_eq!(group.recent, vec!["1", "2", "3"]);
        assert_eq!(group.older, 3);
    }

    #[test]
    fn zero_idle_rows_shows_none_and_counts_them_all() {
        let overview = select(
            vec![host(
                "h",
                vec![
                    session("a", State::Idle, NOW),
                    session("b", State::Idle, NOW - 2 * DAY),
                    session("live", State::Live, NOW),
                ],
            )],
            NOW,
            Limits {
                idle_window_secs: DAY,
                idle_per_host: 0,
            },
        );
        let group = &overview.hosts[0];
        assert!(group.recent.is_empty());
        assert_eq!(group.older, 2);
        assert_eq!(group.live, vec!["live"]);
    }

    #[test]
    fn detached_workers_are_listed_only_when_they_need_you() {
        let overview = pick(vec![host(
            "h",
            vec![
                worker("waiting", State::NeedsYou, NOW),
                worker("running", State::Live, NOW),
                worker("idle", State::Idle, NOW),
                worker("stale", State::Idle, NOW - 30 * DAY),
                session("lead", State::Idle, NOW),
            ],
        )]);
        assert_eq!(overview.needs_you, vec![("h", "waiting")]);
        let group = &overview.hosts[0];
        assert_eq!(group.needs_you, 1);
        assert!(group.live.is_empty());
        assert_eq!(group.recent, vec!["lead"]);
        assert_eq!(group.older, 0);
        assert_eq!(group.other_workers, 3);
    }

    #[test]
    fn a_host_with_only_unlisted_workers_is_quiet() {
        let overview = pick(vec![host(
            "h",
            vec![
                worker("running", State::Live, NOW),
                session("stale", State::Idle, NOW - 2 * DAY),
            ],
        )]);
        let group = &overview.hosts[0];
        assert!(group.quiet());
        assert_eq!(group.other_workers, 1);
        assert_eq!(group.older, 1);
    }

    #[test]
    fn every_host_yields_a_group_in_the_callers_order() {
        let overview = pick(vec![
            host("current", vec![]),
            Host {
                host: "offline",
                online: false,
                sessions: vec![session("saved", State::Idle, NOW - 60)],
            },
            Host {
                host: "gone",
                online: false,
                sessions: vec![],
            },
            host("busy", vec![session("x", State::Live, NOW)]),
        ]);
        let names: Vec<_> = overview.hosts.iter().map(|group| group.host).collect();
        assert_eq!(names, vec!["current", "offline", "gone", "busy"]);
        let online: Vec<_> = overview.hosts.iter().map(|group| group.online).collect();
        assert_eq!(online, vec![true, false, false, true]);
        let quiet: Vec<_> = overview.hosts.iter().map(Group::quiet).collect();
        assert_eq!(quiet, vec![true, false, true, false]);
        assert_eq!(overview.hosts[1].recent, vec!["saved"]);
        assert_eq!(
            overview.hosts[2],
            Group {
                host: "gone",
                online: false,
                needs_you: 0,
                live: vec![],
                recent: vec![],
                older: 0,
                other_workers: 0,
            }
        );
    }

    #[test]
    fn no_hosts_selects_nothing() {
        let overview = pick(vec![]);
        assert!(overview.needs_you.is_empty());
        assert!(overview.hosts.is_empty());
    }

    #[test]
    fn identical_keys_on_two_hosts_stay_separate() {
        let overview = pick(vec![
            host(
                "a",
                vec![
                    session("thread", State::NeedsYou, NOW),
                    session("same", State::Live, NOW),
                ],
            ),
            host(
                "b",
                vec![
                    session("thread", State::NeedsYou, NOW),
                    session("same", State::Idle, NOW),
                ],
            ),
        ]);
        assert_eq!(overview.needs_you, vec![("a", "thread"), ("b", "thread")]);
        assert_eq!(overview.hosts[0].live, vec!["same"]);
        assert!(overview.hosts[0].recent.is_empty());
        assert!(overview.hosts[1].live.is_empty());
        assert_eq!(overview.hosts[1].recent, vec!["same"]);
    }

    #[test]
    fn defaults_are_offered_choices() {
        let limits = Limits::default();
        assert_eq!(limits.idle_window_secs, DAY);
        assert_eq!(limits.idle_per_host, 3);
        assert_eq!(limits.idle_window_label(), Some("24 hours"));
        assert!(IDLE_ROWS.contains(&limits.idle_per_host));
        let labels: Vec<_> = IDLE_WINDOWS.iter().map(|(_, label)| *label).collect();
        assert_eq!(
            labels,
            vec!["1 hour", "8 hours", "24 hours", "3 days", "7 days"]
        );
        assert_eq!(IDLE_ROWS, &[0, 3, 5, 10]);
    }

    #[test]
    fn persisted_choices_are_kept() {
        for (secs, _) in IDLE_WINDOWS {
            for rows in IDLE_ROWS {
                let limits = Limits::from_persisted(Some(*secs), Some(*rows as i64));
                assert_eq!(
                    limits,
                    Limits {
                        idle_window_secs: *secs,
                        idle_per_host: *rows,
                    }
                );
            }
        }
    }

    #[test]
    fn unknown_persisted_values_fall_back_one_by_one() {
        assert_eq!(Limits::from_persisted(None, None), Limits::default());
        assert_eq!(
            Limits::from_persisted(Some(12 * HOUR), Some(0)),
            Limits {
                idle_window_secs: DAY,
                idle_per_host: 0,
            }
        );
        assert_eq!(
            Limits::from_persisted(Some(7 * DAY), Some(4)),
            Limits {
                idle_window_secs: 7 * DAY,
                idle_per_host: 3,
            }
        );
        for (secs, rows) in [
            (Some(-1), Some(-1)),
            (Some(0), Some(i64::MAX)),
            (Some(i64::MIN), Some(i64::MIN)),
            (Some(i64::MAX), Some(1_000)),
        ] {
            assert_eq!(Limits::from_persisted(secs, rows), Limits::default());
        }
        assert_eq!(
            Limits {
                idle_window_secs: 5,
                idle_per_host: 3
            }
            .idle_window_label(),
            None
        );
    }
}
