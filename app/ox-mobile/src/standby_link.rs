//! One short-lived standby session link per paired host, plus the reachability
//! and fallback policy for opening a scope without unnecessary round trips.
//!
//! Opening a session on a paired host used to pay:
//! 1. a signed `choose_project` settings request (1-2 HTTP RTTs plus a host
//!    `Hello` on the server),
//! 2. a fresh WebSocket upgrade, connect challenge, and `Hello` (2-3 RTTs plus
//!    ~100 KB of `Hello`), and
//! 3. `Client::Subscribe` -> `Server::Snapshot`.
//!
//! When the phone is on a picker screen (Projects, Project, Catalog, Routes, or
//! Folders), warming one standby link ahead of time moves step 2 off the tap
//! path. When the target scope is already listed in that link's `Hello`, the
//! host bridge already treats it as reachable, so step 1 is skipped as well,
//! leaving only `Client::Subscribe` on the critical path.
use ox_desk_core::{host_protocol::Scope, runtime::Route};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Maximum age of a parked standby link. Kept short so mobile NAT idle
/// timeouts and host configuration changes do not leave stale sockets around.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(60);

/// Whether the host bridge already allows `Client::Subscribe` for `scope` on a
/// socket whose `Server::Hello` advertised `projects` and `routes`.
///
/// Mirrors `ox_host_web::bridge::Access::reachable` for the `Hello`-listed path
/// (without relying on `app.discovered`). API routes are allowed for any listed
/// project because the host validates provider aliases at launch.
pub(crate) fn scope_reachable_from_hello(
    projects: &[PathBuf],
    routes: &[Route],
    scope: &Scope,
) -> bool {
    projects.iter().any(|project| project == &scope.project)
        && (routes.iter().any(|route| route == &scope.route) || scope.route.is_api())
}

/// How a single subscription attempt on an already-open link failed.
pub(crate) enum SubscribeFailure {
    /// The host explicitly refused the subscription (e.g. `Server::Error` or
    /// unsupported route). Never retried.
    Refused(io::Error),
    /// The underlying socket/transport failed before the host answered. When
    /// the link came from the standby pool, callers retry once on a fresh link.
    Transport(io::Error),
}

impl SubscribeFailure {
    pub(crate) fn into_error(self) -> io::Error {
        match self {
            Self::Refused(error) | Self::Transport(error) => error,
        }
    }
}

/// Subscribe to `scope` using a warm standby link when one is available,
/// skipping `choose_project` whenever the link's `Hello` already lists the
/// scope, and falling back once to a fresh link if a standby socket went stale.
pub(crate) fn subscribe_with_fallback<L, S>(
    mut scope: Scope,
    take_standby: impl FnOnce() -> Option<L>,
    mut open_fresh: impl FnMut() -> io::Result<L>,
    mut is_reachable: impl FnMut(&L, &Scope) -> bool,
    mut choose_project: impl FnMut(&Scope) -> io::Result<PathBuf>,
    mut subscribe_on: impl FnMut(L, Scope) -> Result<S, SubscribeFailure>,
) -> io::Result<S> {
    let mut chosen = false;
    if let Some(link) = take_standby() {
        if !is_reachable(&link, &scope) {
            scope.project = choose_project(&scope)?;
            chosen = true;
        }
        match subscribe_on(link, scope.clone()) {
            Ok(session) => return Ok(session),
            Err(SubscribeFailure::Refused(error)) => return Err(error),
            Err(SubscribeFailure::Transport(_)) => {
                // Standby socket died (e.g. NAT idle drop or host restart);
                // retry once on a fresh authenticated link.
            }
        }
    }
    let link = open_fresh()?;
    if !chosen && !is_reachable(&link, &scope) {
        scope.project = choose_project(&scope)?;
    }
    subscribe_on(link, scope).map_err(SubscribeFailure::into_error)
}

struct Entry<L> {
    link: L,
    opened: Instant,
}

struct State<L> {
    ready: HashMap<String, Entry<L>>,
    warming: HashMap<String, u64>,
    generation: u64,
}

impl<L> Default for State<L> {
    fn default() -> Self {
        Self {
            ready: HashMap::new(),
            warming: HashMap::new(),
            generation: 0,
        }
    }
}

/// One warm, already-`Hello`'d standby link per paired host credential.
pub(crate) struct Pool<L> {
    state: Mutex<Option<State<L>>>,
    max_age: Duration,
}

impl<L> Pool<L> {
    pub(crate) const fn new() -> Self {
        Self::with_max_age(MAX_AGE)
    }

    pub(crate) const fn with_max_age(max_age: Duration) -> Self {
        Self {
            state: Mutex::new(None),
            max_age,
        }
    }

    /// Pre-open one standby link for `key` if none is warm or already opening.
    ///
    /// If `close_except` invalidates `key` while `open` is in flight, the
    /// newly opened link is dropped immediately instead of parked.
    pub(crate) fn warm(&self, key: &str, open: impl FnOnce() -> io::Result<L>) {
        let mut stale = Vec::new();
        let token = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let state = guard.get_or_insert_with(State::default);
            prune_expired(&mut state.ready, self.max_age, &mut stale);
            if state.ready.contains_key(key) || state.warming.contains_key(key) {
                None
            } else {
                state.generation = state.generation.wrapping_add(1);
                let token = state.generation;
                state.warming.insert(key.to_owned(), token);
                Some(token)
            }
        };
        drop(stale);
        let Some(token) = token else {
            return;
        };

        struct WarmingGuard<'a, L> {
            pool: &'a Pool<L>,
            key: String,
            token: u64,
            armed: bool,
        }
        impl<L> Drop for WarmingGuard<'_, L> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let mut guard = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(state) = guard.as_mut()
                    && state.warming.get(&self.key) == Some(&self.token)
                {
                    state.warming.remove(&self.key);
                }
            }
        }

        let mut cleanup = WarmingGuard {
            pool: self,
            key: key.to_owned(),
            token,
            armed: true,
        };
        let opened = open();
        let discard = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            cleanup.armed = false;
            match (guard.as_mut(), opened) {
                (Some(state), Ok(link)) if state.warming.get(key) == Some(&token) => {
                    state.warming.remove(key);
                    state.ready.insert(
                        key.to_owned(),
                        Entry {
                            link,
                            opened: Instant::now(),
                        },
                    )
                }
                (Some(state), Ok(link)) => {
                    // Invalidated while opening; drop outside the lock.
                    if state.warming.get(key) == Some(&token) {
                        state.warming.remove(key);
                    }
                    Some(Entry {
                        link,
                        opened: Instant::now(),
                    })
                }
                (Some(state), Err(_)) => {
                    if state.warming.get(key) == Some(&token) {
                        state.warming.remove(key);
                    }
                    None
                }
                (None, Ok(link)) => Some(Entry {
                    link,
                    opened: Instant::now(),
                }),
                (None, Err(_)) => None,
            }
        };
        drop(discard);
    }

    /// Take a warm standby link for `key` if one is parked and still fresh.
    pub(crate) fn take(&self, key: &str) -> Option<L> {
        let mut stale = Vec::new();
        let taken = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let state = guard.as_mut()?;
            prune_expired(&mut state.ready, self.max_age, &mut stale);
            state.ready.remove(key).map(|entry| entry.link)
        };
        drop(stale);
        taken
    }

    /// Drop every parked link and invalidate every in-flight warm-up except
    /// `keep`. Links are dropped outside the lock.
    pub(crate) fn close_except(&self, keep: Option<&str>) {
        let mut dropped = Vec::new();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(state) = guard.as_mut() else {
                return;
            };
            state.generation = state.generation.wrapping_add(1);
            let remove_ready: Vec<String> = state
                .ready
                .keys()
                .filter(|k| keep != Some(k.as_str()))
                .cloned()
                .collect();
            for key in remove_ready {
                if let Some(entry) = state.ready.remove(&key) {
                    dropped.push(entry.link);
                }
            }
            state.warming.retain(|k, _| keep == Some(k.as_str()));
        }
        drop(dropped);
    }
}

fn prune_expired<L>(ready: &mut HashMap<String, Entry<L>>, max_age: Duration, stale: &mut Vec<L>) {
    let now = Instant::now();
    let expired: Vec<String> = ready
        .iter()
        .filter(|(_, entry)| now.saturating_duration_since(entry.opened) >= max_age)
        .map(|(key, _)| key.clone())
        .collect();
    for key in expired {
        if let Some(entry) = ready.remove(&key) {
            stale.push(entry.link);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;

    #[derive(Debug)]
    struct FakeLink {
        id: usize,
        projects: Vec<PathBuf>,
        routes: Vec<Route>,
        drops: Option<Arc<AtomicUsize>>,
    }

    impl Drop for FakeLink {
        fn drop(&mut self) {
            if let Some(drops) = &self.drops {
                drops.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    fn scope(project: &str, route: Route) -> Scope {
        Scope {
            project: PathBuf::from(project),
            route,
        }
    }

    #[test]
    fn scope_reachability_matches_hello_projects_and_routes_or_api() {
        let projects = vec![PathBuf::from("/work/repo")];
        let routes = vec![Route::CODEX_SUBSCRIPTION];
        assert!(scope_reachable_from_hello(
            &projects,
            &routes,
            &scope("/work/repo", Route::CODEX_SUBSCRIPTION)
        ));
        assert!(scope_reachable_from_hello(
            &projects,
            &routes,
            &scope("/work/repo", Route::codex_api("default".into()))
        ));
        let claude_subscription = Route {
            runtime: ox_desk_core::runtime::Runtime::Claude,
            billing: ox_desk_core::runtime::Billing::Subscription,
        };
        assert!(!scope_reachable_from_hello(
            &projects,
            &routes,
            &scope("/work/repo", claude_subscription)
        ));
        assert!(!scope_reachable_from_hello(
            &projects,
            &routes,
            &scope("/work/other", Route::CODEX_SUBSCRIPTION)
        ));
    }

    #[test]
    fn warm_reachable_scope_skips_choose_project_and_fresh_open() {
        let fresh_opens = AtomicUsize::new(0);
        let chooses = AtomicUsize::new(0);
        let target = scope("/work/repo", Route::CODEX_SUBSCRIPTION);
        let standby = FakeLink {
            id: 1,
            projects: vec![PathBuf::from("/work/repo")],
            routes: vec![Route::CODEX_SUBSCRIPTION],
            drops: None,
        };
        let (used_id, used_scope) = subscribe_with_fallback(
            target.clone(),
            || Some(standby),
            || {
                fresh_opens.fetch_add(1, Ordering::SeqCst);
                unreachable!("fresh open should not run");
            },
            |link, scope| scope_reachable_from_hello(&link.projects, &link.routes, scope),
            |_| {
                chooses.fetch_add(1, Ordering::SeqCst);
                unreachable!("choose_project should not run");
            },
            |link, scope| Ok((link.id, scope)),
        )
        .unwrap();
        assert_eq!(used_id, 1);
        assert_eq!(used_scope, target);
        assert_eq!(fresh_opens.load(Ordering::SeqCst), 0);
        assert_eq!(chooses.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn warm_unreachable_scope_calls_choose_project_and_reuses_standby_link() {
        let fresh_opens = AtomicUsize::new(0);
        let chooses = AtomicUsize::new(0);
        let standby = FakeLink {
            id: 7,
            projects: vec![PathBuf::from("/work/existing")],
            routes: vec![Route::CODEX_SUBSCRIPTION],
            drops: None,
        };
        let (used_id, used_scope) = subscribe_with_fallback(
            scope("/work/symlink-folder", Route::CODEX_SUBSCRIPTION),
            || Some(standby),
            || {
                fresh_opens.fetch_add(1, Ordering::SeqCst);
                unreachable!("fresh open should not run when standby succeeds");
            },
            |link, scope| scope_reachable_from_hello(&link.projects, &link.routes, scope),
            |_| {
                chooses.fetch_add(1, Ordering::SeqCst);
                Ok(PathBuf::from("/real/folder"))
            },
            |link, scope| Ok((link.id, scope)),
        )
        .unwrap();
        assert_eq!(used_id, 7);
        assert_eq!(used_scope.project, PathBuf::from("/real/folder"));
        assert_eq!(fresh_opens.load(Ordering::SeqCst), 0);
        assert_eq!(chooses.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dead_standby_link_falls_back_once_to_fresh_link() {
        let fresh_opens = AtomicUsize::new(0);
        let chooses = AtomicUsize::new(0);
        let standby = FakeLink {
            id: 1,
            projects: vec![PathBuf::from("/work/repo")],
            routes: vec![Route::CODEX_SUBSCRIPTION],
            drops: None,
        };
        let (used_id, used_scope) = subscribe_with_fallback(
            scope("/work/repo", Route::CODEX_SUBSCRIPTION),
            || Some(standby),
            || {
                fresh_opens.fetch_add(1, Ordering::SeqCst);
                Ok(FakeLink {
                    id: 2,
                    projects: vec![PathBuf::from("/work/repo")],
                    routes: vec![Route::CODEX_SUBSCRIPTION],
                    drops: None,
                })
            },
            |link, scope| scope_reachable_from_hello(&link.projects, &link.routes, scope),
            |_| {
                chooses.fetch_add(1, Ordering::SeqCst);
                Ok(PathBuf::from("/work/repo"))
            },
            |link, scope| {
                if link.id == 1 {
                    Err(SubscribeFailure::Transport(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "standby died",
                    )))
                } else {
                    Ok((link.id, scope))
                }
            },
        )
        .unwrap();
        assert_eq!(used_id, 2);
        assert_eq!(used_scope.project, PathBuf::from("/work/repo"));
        assert_eq!(fresh_opens.load(Ordering::SeqCst), 1);
        assert_eq!(chooses.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn host_refusal_on_standby_link_is_not_retried() {
        let fresh_opens = AtomicUsize::new(0);
        let standby = FakeLink {
            id: 1,
            projects: vec![PathBuf::from("/work/repo")],
            routes: vec![Route::CODEX_SUBSCRIPTION],
            drops: None,
        };
        let error = subscribe_with_fallback(
            scope("/work/repo", Route::CODEX_SUBSCRIPTION),
            || Some(standby),
            || {
                fresh_opens.fetch_add(1, Ordering::SeqCst);
                unreachable!("refused subscription must not open a fresh link");
            },
            |link, scope| scope_reachable_from_hello(&link.projects, &link.routes, scope),
            |_| unreachable!(),
            |_link, _scope| -> Result<(), SubscribeFailure> {
                Err(SubscribeFailure::Refused(io::Error::other(
                    "route disabled",
                )))
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "route disabled");
        assert_eq!(fresh_opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn pool_coalesces_concurrent_warms_and_discards_invalidated_inflight_link() {
        let pool = Arc::new(Pool::new());
        let opens = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let p1 = Arc::clone(&pool);
        let o1 = Arc::clone(&opens);
        let d1 = Arc::clone(&drops);
        let e1 = Arc::clone(&entered);
        let r1 = Arc::clone(&release);
        let t1 = thread::spawn(move || {
            p1.warm("host-a", || {
                o1.fetch_add(1, Ordering::SeqCst);
                e1.wait();
                r1.wait();
                Ok(FakeLink {
                    id: 10,
                    projects: Vec::new(),
                    routes: Vec::new(),
                    drops: Some(d1),
                })
            });
        });

        // Wait until t1 is inside `open()`, then attempt a second warm (must coalesce)
        // and invalidate via `close_except(None)` before letting t1 finish.
        entered.wait();
        pool.warm("host-a", || {
            opens.fetch_add(1, Ordering::SeqCst);
            Ok(FakeLink {
                id: 11,
                projects: Vec::new(),
                routes: Vec::new(),
                drops: None,
            })
        });
        assert_eq!(opens.load(Ordering::SeqCst), 1);

        pool.close_except(None);
        release.wait();
        t1.join().unwrap();

        assert!(pool.take("host-a").is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pool_expires_stale_standby_links() {
        let pool = Pool::with_max_age(Duration::from_millis(15));
        let drops = Arc::new(AtomicUsize::new(0));
        pool.warm("host-a", || {
            Ok(FakeLink {
                id: 1,
                projects: Vec::new(),
                routes: Vec::new(),
                drops: Some(Arc::clone(&drops)),
            })
        });
        thread::sleep(Duration::from_millis(25));
        assert!(pool.take("host-a").is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
