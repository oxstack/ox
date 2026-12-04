//! A signed phone reads one generic phase from the live host projection.
use crate::{admin::DeviceClass, bridge, push_relay::RoutingToken, server::App};
use ox_desk_core::host_protocol::{
    Change, Client, LIVE_ACTIVITY_STATUS, LiveActivityStatus, Scope, Server, SessionView, VERSION,
    supported,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::{Future, poll_fn},
    io,
    sync::Mutex,
    task::Poll,
    time::{Duration, Instant},
};
use tokio::io::BufReader;
use tokio::sync::Notify;

pub(crate) async fn read(app: &App, scope: &Scope, thread: &str) -> LiveActivityStatus {
    tokio::time::timeout(Duration::from_secs(4), read_host(app, scope, thread))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(LiveActivityStatus::Unknown)
}

async fn read_host(app: &App, scope: &Scope, thread: &str) -> io::Result<LiveActivityStatus> {
    let host = bridge::connect(&app.host).await?;
    let (reader, mut writer) = host.into_split();
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    let Server::Hello {
        version,
        capabilities,
        projects,
        routes,
        ..
    } = serde_json::from_slice(&bridge::line(&mut reader, &mut buf).await?)?
    else {
        return Ok(LiveActivityStatus::Unknown);
    };
    let access =
        bridge::Access::for_phone(projects.into_iter().collect(), routes.into_iter().collect());
    if !supported(version)
        || !capabilities
            .iter()
            .any(|entry| entry == LIVE_ACTIVITY_STATUS)
        || !access.reachable(app, scope)
    {
        return Ok(LiveActivityStatus::Unknown);
    }
    bridge::write(
        &mut writer,
        &Client::ReadLiveActivity {
            scope: scope.clone(),
            thread: thread.to_owned(),
        },
    )
    .await?;
    for _ in 0..8 {
        match serde_json::from_slice(&bridge::line(&mut reader, &mut buf).await?)? {
            Server::LiveActivity { status } => return Ok(status),
            Server::Error { .. } => break,
            _ => {}
        }
    }
    Ok(LiveActivityStatus::Unknown)
}

/// One ActivityKit token is kept per phone, only in memory. The system caps
/// each Live Activity at eight hours; keeping an expired token cannot help.
const LEASE_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_DEVICES: usize = 64;
const STOP_LIFETIME: Duration = Duration::from_secs(120);
const MAX_STOPS: usize = 128;

struct Lease {
    id: String,
    scope: Scope,
    thread: String,
    turn: String,
    token: RoutingToken,
    expires: Instant,
}

#[derive(Debug, Eq, PartialEq)]
struct Completion {
    device: String,
    id: String,
    token: RoutingToken,
}

#[derive(Default)]
pub(crate) struct Leases {
    state: Mutex<Registry>,
    changed: Notify,
}

#[derive(Default)]
struct Registry {
    devices: HashMap<String, Lease>,
    completing: HashMap<String, HashSet<String>>,
    // A lost or delayed signed request must not revive a stopped activity.
    stopped: VecDeque<(String, String, Instant)>,
}

fn live_phone(app: &App, id: &str) -> bool {
    let state = app.state.lock().unwrap();
    state.alive(id) && state.device_class(id) == Some(DeviceClass::Phone)
}

/// The caller must already have proved the settings body and device class.
pub(crate) async fn track(
    app: &App,
    device: &str,
    scope: Scope,
    thread: String,
    turn: String,
    id: String,
    token: RoutingToken,
) -> bool {
    let Some(service) = app.push_relay.as_ref() else {
        return false;
    };
    if !service
        .relay()
        .await
        .is_some_and(|relay| relay.supports_live_activity())
    {
        return false;
    }
    let current = read(app, &scope, &thread).await;
    let verified_turn = match current {
        LiveActivityStatus::Running { turn } => Some(turn),
        LiveActivityStatus::NeedsApproval { turn } => turn,
        _ => None,
    };
    if verified_turn.as_deref() != Some(&turn) || !live_phone(app, device) {
        return false;
    }
    service.live_activities.set(
        device,
        Lease {
            id,
            scope,
            thread,
            turn,
            token,
            expires: Instant::now() + LEASE_LIFETIME,
        },
    )
}

impl Leases {
    fn set(&self, device: &str, lease: Lease) -> bool {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        state.devices.retain(|_, entry| entry.expires > now);
        state.stopped.retain(|(_, _, until)| *until > now);
        if state
            .stopped
            .iter()
            .any(|(who, id, _)| who == device && id == &lease.id)
            || state
                .completing
                .get(device)
                .is_some_and(|ids| ids.contains(&lease.id))
            || (state.devices.len() >= MAX_DEVICES && !state.devices.contains_key(device))
        {
            return false;
        }
        if let Some(previous) = state
            .devices
            .get(device)
            .filter(|previous| previous.id == lease.id)
        {
            if previous.scope != lease.scope
                || previous.thread != lease.thread
                || previous.turn != lease.turn
            {
                return false;
            }
            if previous.token == lease.token {
                return true;
            }
        }
        state.devices.insert(device.to_owned(), lease);
        self.changed.notify_one();
        true
    }

    pub(crate) fn clear(&self, device: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(ids) = state.completing.get_mut(device) {
            ids.remove(id);
        }
        if state
            .devices
            .get(device)
            .is_some_and(|lease| lease.id == id)
        {
            state.devices.remove(device);
            self.changed.notify_one();
        }
        state
            .stopped
            .retain(|(who, stopped_id, _)| who != device || stopped_id != id);
        if state.stopped.len() == MAX_STOPS {
            state.stopped.pop_front();
        }
        state.stopped.push_back((
            device.to_owned(),
            id.to_owned(),
            Instant::now() + STOP_LIFETIME,
        ));
    }

    fn pending(&self, app: &App) -> bool {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        state
            .devices
            .retain(|device, lease| lease.expires > now && live_phone(app, device));
        !state.devices.is_empty()
    }

    fn completed(&self, scope: &Scope, rows: &[SessionView]) -> Vec<Completion> {
        let mut state = self.state.lock().unwrap();
        let mut completed = Vec::new();
        let now = Instant::now();
        state.devices.retain(|device, lease| {
            if lease.expires <= now {
                return false;
            }
            if &lease.scope == scope
                && rows.iter().any(|row| {
                    row.id == lease.thread
                        && row
                            .last_result()
                            .is_some_and(|result| result.turn == lease.turn)
                })
            {
                completed.push(Completion {
                    device: device.clone(),
                    id: lease.id.clone(),
                    token: lease.token.clone(),
                });
                return false;
            }
            true
        });
        for completion in &completed {
            state
                .completing
                .entry(completion.device.clone())
                .or_default()
                .insert(completion.id.clone());
        }
        completed
    }

    async fn deliver_completion(&self, completion: &Completion, send: impl Future) {
        let mut send = std::pin::pin!(send);
        poll_fn(|cx| {
            // Serialize each poll with StopLiveActivity. A request that has
            // already reached the relay cannot be recalled.
            let state = self.state.lock().unwrap();
            if state
                .completing
                .get(&completion.device)
                .is_some_and(|ids| ids.contains(&completion.id))
            {
                send.as_mut().poll(cx).map(|_| ())
            } else {
                Poll::Ready(())
            }
        })
        .await;
    }
}

/// Read compact catalog updates only while at least one opted-in phone has an
/// activity. A fresh snapshot after a reconnect can settle a missed result;
/// absence, route loss, and feed closure never stand for completion.
pub(crate) async fn watch(app: App) {
    let Some(service) = app.push_relay.as_ref() else {
        return;
    };
    let leases = &service.live_activities;
    loop {
        if !leases.pending(&app) {
            leases.changed.notified().await;
            continue;
        }
        if watch_catalog(&app, leases).await.is_err() && leases.pending(&app) {
            tokio::select! {
                _ = leases.changed.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(3)) => {},
            }
        }
    }
}

async fn watch_catalog(app: &App, leases: &Leases) -> io::Result<()> {
    let host = bridge::connect(&app.host).await?;
    let (reader, mut writer) = host.into_split();
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    let hello =
        tokio::time::timeout(Duration::from_secs(4), bridge::line(&mut reader, &mut buf)).await??;
    if !matches!(serde_json::from_slice::<Server>(&hello)?, Server::Hello { version, .. } if supported(version))
    {
        return Err(io::Error::other("Incompatible host catalog"));
    }
    bridge::write(&mut writer, &Client::WatchCatalog).await?;
    let mut prune = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(60),
        Duration::from_secs(60),
    );
    while leases.pending(app) {
        let bytes = tokio::select! {
            // Refresh the snapshot after a new registration, but only while
            // reading. A drained completion owns its send until it settles.
            _ = leases.changed.notified() => return Ok(()),
            _ = prune.tick() => continue,
            frame = bridge::line(&mut reader, &mut buf) => frame?,
        };
        let mut matches = Vec::new();
        match serde_json::from_slice(&bytes)? {
            Server::Snapshot { scopes, .. } => {
                for state in scopes {
                    matches.extend(leases.completed(&state.scope, &state.sessions));
                }
            }
            Server::Delta { scope, changes, .. } => {
                for change in changes {
                    let rows = match &change {
                        Change::Sessions { sessions } => sessions.as_slice(),
                        Change::Session { session } => std::slice::from_ref(session),
                        _ => continue,
                    };
                    matches.extend(leases.completed(&scope, rows));
                }
            }
            Server::Error { .. } => return Err(io::Error::other("Host catalog closed")),
            _ => {}
        }
        if !matches.is_empty() {
            send_completions(app, leases, matches).await;
            // This watcher owns the whole batch, including discarded sends
            // when relay configuration was unavailable.
            leases.state.lock().unwrap().completing.clear();
        }
    }
    Ok(())
}

async fn send_completions(app: &App, leases: &Leases, matches: Vec<Completion>) {
    use futures_util::{StreamExt, stream};

    let Some(service) = app.push_relay.as_ref() else {
        return;
    };
    let Some(relay) = service
        .relay()
        .await
        .filter(|relay| relay.supports_live_activity())
    else {
        return;
    };
    stream::iter(matches)
        .for_each_concurrent(4, |completion| {
            let relay = &relay;
            async move {
                if live_phone(app, &completion.device)
                    && service.still_configured_for(relay).await
                    && live_phone(app, &completion.device)
                {
                    leases
                        .deliver_completion(&completion, relay.end_live_activity(&completion.token))
                        .await;
                }
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;
    use serde_json::json;

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn lease(id: &str, marker: &str) -> Lease {
        Lease {
            id: id.into(),
            scope: scope("/fixture"),
            thread: "exact-thread".into(),
            turn: "selected-turn".into(),
            token: RoutingToken::new(&marker.repeat(64)).unwrap(),
            expires: Instant::now() + LEASE_LIFETIME,
        }
    }

    fn row(thread: &str, turn: &str) -> SessionView {
        serde_json::from_value(json!({
            "id": thread, "title": "", "status": "idle", "updated_at": 2,
            "capabilities": [], "detail": {"last_result":{"turn":turn,"completed_at":2,"outcome":"completed"}},
        })).unwrap()
    }

    #[test]
    fn completion_has_to_match_scope_thread_and_turn_and_is_consumed_once() {
        let leases = Leases::default();
        let target = scope("/fixture");
        assert!(leases.set("device", lease("activity", "a")));
        assert!(
            leases
                .completed(&scope("/other"), &[row("exact-thread", "selected-turn")])
                .is_empty()
        );
        assert!(
            leases
                .completed(
                    &target,
                    &[
                        row("other-thread", "selected-turn"),
                        row("exact-thread", "previous-turn")
                    ]
                )
                .is_empty()
        );
        let finished = row("exact-thread", "selected-turn");
        assert_eq!(
            leases.completed(&target, std::slice::from_ref(&finished)),
            vec![Completion {
                device: "device".into(),
                id: "activity".into(),
                token: lease("activity", "a").token,
            }]
        );
        assert!(leases.completed(&target, &[finished]).is_empty());
    }

    #[test]
    fn late_registration_cannot_revive_a_stopped_activity_or_clear_a_replacement() {
        let leases = Leases::default();
        leases.clear("device", "old");
        assert!(!leases.set("device", lease("old", "a")));
        assert!(leases.set("device", lease("new", "b")));
        assert!(leases.set("device", lease("new", "c")));
        let mut retargeted = lease("new", "d");
        retargeted.turn = "wrong-turn".into();
        assert!(!leases.set("device", retargeted));
        leases.clear("device", "old");
        assert_eq!(
            leases.completed(&scope("/fixture"), &[row("exact-thread", "selected-turn")]),
            vec![Completion {
                device: "device".into(),
                id: "new".into(),
                token: lease("new", "c").token,
            }]
        );
    }

    #[tokio::test]
    async fn stopping_one_drained_activity_prevents_its_relay_request() {
        let leases = Leases::default();
        assert!(leases.set("phone", lease("old", "a")));
        let finished = [row("exact-thread", "selected-turn")];
        let old = leases
            .completed(&scope("/fixture"), &finished)
            .pop()
            .unwrap();
        assert!(leases.set("phone", lease("replacement", "b")));
        let replacement = leases
            .completed(&scope("/fixture"), &finished)
            .pop()
            .unwrap();

        leases.clear("phone", "old");
        assert!(!leases.set("phone", lease("old", "a")));
        leases
            .deliver_completion(&old, async { panic!("stopped delivery reached the relay") })
            .await;
        let mut sent = false;
        leases
            .deliver_completion(&replacement, async { sent = true })
            .await;
        assert!(sent);
    }

    #[tokio::test]
    async fn stopped_delivery_is_not_polled_again_while_waiting_for_the_relay() {
        let leases = Leases::default();
        assert!(leases.set("phone", lease("activity", "a")));
        let completion = leases
            .completed(&scope("/fixture"), &[row("exact-thread", "selected-turn")])
            .pop()
            .unwrap();
        let mut polls = 0;
        {
            let send = poll_fn(|_| {
                polls += 1;
                Poll::<()>::Pending
            });
            let mut delivery = std::pin::pin!(leases.deliver_completion(&completion, send));
            assert!(futures_util::poll!(delivery.as_mut()).is_pending());
            leases.clear("phone", "activity");
            assert!(futures_util::poll!(delivery.as_mut()).is_ready());
        }
        assert_eq!(polls, 1);
    }
}
