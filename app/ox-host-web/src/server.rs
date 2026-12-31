use crate::devices::{ClientIdentity, PLATFORM_HEADER, VERSION_HEADER};
#[path = "project_edits.rs"]
mod project_edits;
#[path = "project_picker.rs"]
mod project_picker;
use crate::{
    admin::{Reply, Request},
    bridge, push,
    state::{self, Purpose, State},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, State as Extract, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Request as HttpRequest, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Semaphore,
};

/// Bounded FIFO-evicting set of discovered `(project, route)` scopes.
/// Evicts the oldest scope at capacity instead of returning permanent 429s.
#[derive(Default)]
pub(crate) struct DiscoveredScopes {
    order: std::collections::VecDeque<ox_desk_core::host_protocol::Scope>,
    set: std::collections::HashSet<ox_desk_core::host_protocol::Scope>,
}

impl DiscoveredScopes {
    pub(crate) const CAPACITY: usize = 8192;

    pub(crate) fn insert(&mut self, scope: ox_desk_core::host_protocol::Scope) -> bool {
        if self.set.contains(&scope) {
            return false;
        }
        while self.set.len() >= Self::CAPACITY {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(scope.clone());
        self.set.insert(scope)
    }

    pub(crate) fn contains(&self, scope: &ox_desk_core::host_protocol::Scope) -> bool {
        self.set.contains(scope)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &ox_desk_core::host_protocol::Scope> {
        self.set.iter()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.set.len()
    }
}

#[derive(Clone)]
pub(crate) struct App {
    pub state: Arc<Mutex<State>>,
    pub host: Arc<PathBuf>,
    pub inventory: Arc<crate::inventory::Cache>,
    pub slots: Arc<Semaphore>,
    pub(crate) terminals: operator::Registry,
    /// Shells linked hosts opened here under their command grant.
    pub(crate) shells: crate::host_shell::Registry,
    pub jobs: Option<crate::linked_jobs::Dispatch>,
    pub moves: Option<crate::move_transport::Receiver>,
    pub discovered: Arc<Mutex<DiscoveredScopes>>,
    /// Native push enrollment under the host's existing state directory.
    /// `None` in tests that do not exercise it; the server always sets it.
    pub push_relay: Option<Arc<crate::push_relay::service::Service>>,
}
#[path = "approval_lookup.rs"]
mod approval_lookup;
#[path = "iroh_serve.rs"]
mod iroh_serve;
#[path = "key_transfer.rs"]
mod key_transfer;
#[path = "operator.rs"]
pub(crate) mod operator;
#[path = "operator_approval.rs"]
mod operator_approval;
#[path = "operator_handoff.rs"]
mod operator_handoff;
#[path = "remote_settings.rs"]
mod remote_settings;
#[path = "weather.rs"]
mod weather;
#[path = "worker_links.rs"]
mod worker_links;
pub(crate) fn background_keychain() -> Result<(), &'static str> {
    // This runs inside ox-host, which has no window to answer Keychain prompts.
    #[cfg(target_os = "macos")]
    {
        use security_framework::os::macos::keychain::{KeychainUserInteractionLock, SecKeychain};
        static NONINTERACTIVE: std::sync::OnceLock<Option<KeychainUserInteractionLock>> =
            std::sync::OnceLock::new();
        if NONINTERACTIVE
            .get_or_init(|| SecKeychain::disable_user_interaction().ok())
            .is_none()
        {
            return Err("The background host could not open Keychain without a prompt.");
        }
    }
    Ok(())
}
type ErrCode = StatusCode;
const DENY: StatusCode = StatusCode::FORBIDDEN;
pub fn run(state_dir: PathBuf, host_socket: PathBuf) -> io::Result<()> {
    run_with_jobs(state_dir, host_socket, None)
}
pub fn run_with_jobs(
    state_dir: PathBuf,
    host_socket: PathBuf,
    jobs: Option<crate::linked_jobs::Dispatch>,
) -> io::Result<()> {
    run_with_receivers(state_dir, host_socket, jobs, None)
}
pub fn run_with_receivers(
    state_dir: PathBuf,
    host_socket: PathBuf,
    jobs: Option<crate::linked_jobs::Dispatch>,
    moves: Option<crate::move_transport::Receiver>,
) -> io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(serve(state_dir, host_socket, jobs, moves))
}
async fn serve(
    dir: PathBuf,
    socket: PathBuf,
    jobs: Option<crate::linked_jobs::Dispatch>,
    moves: Option<crate::move_transport::Receiver>,
) -> io::Result<()> {
    let store = State::load(&dir)?;
    // The key this host dials linked hosts with is kept, so its relay can
    // admit it.
    let client_key = crate::relay::client_key_path(&dir);
    crate::iroh_link::set_address_cache(dir.join("iroh-addresses.json"));
    crate::iroh_link::set_key_source(move || crate::iroh_link::load_or_create_key(&client_key));
    crate::worker_checkout::receiver::recover(&store.worker_directory())?;
    if moves.is_some() {
        state::move_staging::recover(&dir)?;
    }
    let app = App {
        jobs,
        moves,
        state: Arc::new(Mutex::new(store)),
        host: Arc::new(socket),
        slots: Arc::new(Semaphore::new(64)),
        inventory: Default::default(),
        discovered: Default::default(),
        terminals: Default::default(),
        shells: Default::default(),
        push_relay: Some(Arc::new(crate::push_relay::service::Service::new(
            dir.clone(),
        ))),
    };
    worker_links::start_pause_timer(app.clone());
    let local = crate::admin::socket_path(&dir);
    state::private_dir(local.parent().expect("admin socket directory"))?;
    if let Ok(meta) = fs::symlink_metadata(&local) {
        if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("Remote administration socket is occupied"));
        }
        // A previous ox-host can still be finishing process teardown for a few
        // milliseconds after dropping owner.lock and host.sock. Wait briefly
        // for its admin listener to close before refusing to bind.
        let until = tokio::time::Instant::now() + Duration::from_secs(2);
        while std::os::unix::net::UnixStream::connect(&local).is_ok() {
            if tokio::time::Instant::now() >= until {
                return Err(io::Error::other("Remote administration socket is occupied"));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        match fs::remove_file(&local) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    let admin = UnixListener::bind(&local)?;
    fs::set_permissions(&local, fs::Permissions::from_mode(0o600))?;
    let mut iroh = None;
    if app.state.lock().unwrap().iroh_enabled() {
        match start_iroh(&app).await {
            Ok(active) => iroh = Some(active),
            Err(e) => eprintln!("ox-host: could not restore remote access on the host key: {e}"),
        }
    }
    tokio::spawn(push::watch(app.clone()));
    tokio::spawn(crate::live_activity::watch(app.clone()));
    tokio::spawn(crate::push_relay::service::watch(app.clone()));
    tokio::spawn(crate::relay::watch(app.clone()));
    crate::host_shell::watch(app.clone());
    let (use_tx, mut use_rx) = tokio::sync::mpsc::channel::<()>(1);
    app.state.lock().unwrap().enable_deferred_use_flush(use_tx);
    tokio::spawn({
        let app = app.clone();
        async move {
            while use_rx.recv().await.is_some() {
                let _ = run_state_disk(
                    &app,
                    |s| Ok((s.prepare_pending_use_flush()?, ())),
                    |_, _| {},
                )
                .await;
            }
        }
    });
    loop {
        let mut stream = match admin.accept().await {
            Ok((stream, _)) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err),
        };
        // On macOS, getpeereid fails with ENOTCONN if the peer disconnected
        // before peer_cred runs; drop that connection instead of exiting serve.
        let Ok(cred) = stream.peer_cred() else {
            continue;
        };
        if cred.uid() != unsafe { libc::geteuid() } {
            continue;
        }
        let mut reader = BufReader::new(stream);
        let Ok(Ok(req)) =
            tokio::time::timeout(Duration::from_secs(3), read_request(&mut reader)).await
        else {
            continue;
        };
        if let Request::Terminal { request } = req {
            let buffered = reader.buffer().to_vec();
            tokio::spawn(operator::local(
                app.clone(),
                reader.into_inner(),
                buffered,
                request,
            ));
            continue;
        }
        stream = reader.into_inner();
        if matches!(
            req,
            Request::Update { .. } | Request::WorkerLinks { .. } | Request::HostService { .. }
        ) {
            let active = app.clone();
            tokio::spawn(async move {
                let state_dir = active.state.lock().unwrap().dir().to_owned();
                let result = tokio::task::spawn_blocking(move || -> io::Result<Reply> {
                    let mut reply = active.state.lock().unwrap().reply(None);
                    match req {
                        Request::Update { command } => {
                            reply.update = Some(crate::host_updates::control(command)?)
                        }
                        Request::WorkerLinks { command } => {
                            reply.worker_links =
                                Some(worker_links::execute(&active, None, command)?)
                        }
                        Request::HostService { enabled } => {
                            let paths = ox_host_service::Paths {
                                socket: (*active.host).clone(),
                                state_dir: active.state.lock().unwrap().dir().to_owned(),
                            };
                            reply.host_service = Some(crate::host_service::apply(&paths, enabled)?);
                        }
                        _ => unreachable!(),
                    }
                    Ok(reply)
                })
                .await
                .map_err(|_| "Host settings service stopped".to_owned())
                .and_then(|s| s.map_err(|e| e.to_string()));
                let should_stop = matches!(
                    &result,
                    Ok(reply) if reply.host_service.as_ref().is_some_and(|s| s.stopping)
                );
                if let Ok(mut bytes) = serde_json::to_vec(&result) {
                    bytes.push(b'\n');
                    let _ = tokio::time::timeout(Duration::from_secs(2), stream.write_all(&bytes))
                        .await;
                    let _ = tokio::time::timeout(Duration::from_secs(1), stream.flush()).await;
                }
                if should_stop {
                    crate::host_service::schedule_service_stop(state_dir);
                }
            });
            continue;
        }
        let result = administer(&app, &mut iroh, req)
            .await
            .map_err(|e| e.to_string());
        if let Ok(mut bytes) = serde_json::to_vec(&result) {
            bytes.push(b'\n');
            let _ = tokio::time::timeout(Duration::from_secs(2), stream.write_all(&bytes)).await;
        }
    }
}
async fn read_request(stream: &mut BufReader<UnixStream>) -> io::Result<Request> {
    let mut bytes = Vec::new();
    stream
        .take(16 * 1024 + 1)
        .read_until(b'\n', &mut bytes)
        .await?;
    if bytes.len() > 16 * 1024 || !bytes.ends_with(b"\n") {
        return Err(io::Error::other("Invalid request"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}
/// Run a synchronous `State` operation on Tokio's blocking pool, serialized
/// behind `persist_lock` inside an independent task so cancelling a remote
/// request never drops the persistence guard before the disk write finishes.
pub(crate) async fn run_state<T: Send + 'static>(
    app: &App,
    f: impl FnOnce(&mut State) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let state = Arc::clone(&app.state);
    let persist_lock = { state.lock().unwrap().persist_lock() };
    tokio::spawn(async move {
        let _guard = persist_lock.lock_owned().await;
        tokio::task::spawn_blocking(move || f(&mut state.lock().unwrap()))
            .await
            .map_err(|_| io::Error::other("Remote state task stopped"))?
    })
    .await
    .map_err(|_| io::Error::other("Remote state task stopped"))?
}

/// Run a disk-persisting `State` mutation without holding `app.state`'s mutex
/// across `fsync`: `prepare` runs in memory under `app.state`, `write_to_disk`
/// runs on Tokio's blocking pool with `app.state` unlocked, and `commit`
/// applies the durable state under `app.state`.
///
/// The serialized prepare -> write -> commit pipeline runs inside an
/// independent `tokio::spawn` task so dropping/cancelling the caller's request
/// future (e.g. on remote disconnect) never abandons an in-flight disk write
/// without committing it to memory or releasing `persist_lock` in order.
pub(crate) async fn run_state_disk<T: Send + 'static>(
    app: &App,
    prepare: impl FnOnce(&State) -> io::Result<(Option<state::StagedDiskWrite>, T)> + Send + 'static,
    commit: impl FnOnce(&mut State, &T) + Send + 'static,
) -> io::Result<T> {
    let state = Arc::clone(&app.state);
    let persist_lock = { state.lock().unwrap().persist_lock() };
    tokio::spawn(async move {
        let _guard = persist_lock.lock_owned().await;
        let (staged, value) = {
            let state = state.lock().unwrap();
            prepare(&state)?
        };
        if let Some(mut staged) = staged {
            let plan = staged.take_plan();
            tokio::task::spawn_blocking(move || plan.write_to_disk())
                .await
                .map_err(|_| io::Error::other("Remote state task stopped"))??;
            let mut state = state.lock().unwrap();
            state.commit_update(staged);
            commit(&mut state, &value);
        }
        Ok(value)
    })
    .await
    .map_err(|_| io::Error::other("Remote state task stopped"))?
}

/// Record a peer's iroh endpoint off the single-threaded reactor without
/// holding `app.state` across disk `fsync`.
pub(crate) async fn note_endpoint(app: &App, id: &str, endpoint: &str) {
    if !app.state.lock().unwrap().needs_endpoint(id, endpoint) {
        return;
    }
    let id = id.to_owned();
    let endpoint = endpoint.to_owned();
    let _ = run_state_disk(
        app,
        move |s| Ok((s.prepare_note_endpoint(&id, &endpoint)?, ())),
        |s, _| s.signal(),
    )
    .await;
}

/// Start answering on the host key and record its address.
async fn start_iroh(app: &App) -> io::Result<iroh_serve::Listener> {
    let (origin, listener) = iroh_serve::start(app.clone()).await?;
    let next = Some(origin);
    let next_for_prep = next.clone();
    let saved = run_state_disk(
        app,
        move |s| Ok((s.prepare_set_iroh(&next_for_prep)?, ())),
        |_, _| {},
    )
    .await;
    if let Err(e) = saved {
        listener.stop().await;
        return Err(e);
    }
    app.state.lock().unwrap().commit_set_iroh(next);
    Ok(listener)
}
async fn administer(
    app: &App,
    iroh: &mut Option<iroh_serve::Listener>,
    req: Request,
) -> io::Result<Reply> {
    let mut pairing = None;
    match req {
        Request::WorkerAccess {
            id,
            before,
            may_launch,
            ceiling,
            may_sync_memory,
            may_accept_moves,
        } => {
            run_state_disk(
                app,
                move |s| {
                    Ok((
                        Some(s.prepare_edit_worker(
                            &id,
                            &before,
                            may_launch,
                            ceiling,
                            may_sync_memory,
                            may_accept_moves,
                        )?),
                        (),
                    ))
                },
                |s, _| s.signal(),
            )
            .await?
        }
        Request::RoutineAccess {
            id,
            before,
            enabled,
        } => {
            run_state_disk(
                app,
                move |s| Ok((Some(s.prepare_routine_access(&id, &before, enabled)?), ())),
                |s, _| s.signal(),
            )
            .await?;
        }
        Request::CommandAccess {
            id,
            before,
            enabled,
        } => {
            run_state_disk(
                app,
                move |s| Ok((Some(s.prepare_command_access(&id, &before, enabled)?), ())),
                |s, _| s.signal(),
            )
            .await?;
            if !enabled {
                app.shells.end_denied(&app.state);
            }
        }
        Request::Update { .. } | Request::WorkerLinks { .. } | Request::HostService { .. } => {
            unreachable!("handled before remote access administration")
        }
        Request::HostProfile { edit } => {
            return run_state(app, move |s| {
                let mut reply = s.reply(None);
                reply.profile = Some(s.host_profile(edit)?);
                Ok(reply)
            })
            .await;
        }
        Request::PushService { edit } => {
            return run_state(app, move |s| {
                let mut reply = s.reply(None);
                reply.push_service = Some(s.push_service(edit)?);
                Ok(reply)
            })
            .await;
        }
        Request::Relay { edit } => {
            if let Some(edit) = edit {
                let dir = app.state.lock().unwrap().dir().to_owned();
                tokio::task::spawn_blocking(move || crate::relay::apply(&dir, edit))
                    .await
                    .map_err(|_| io::Error::other("Relay settings task stopped"))??;
                // The listener's relays and address record follow the
                // setting without a restart, so paired devices stay connected.
                crate::relay::wake();
            }
        }
        Request::Status => {}
        Request::Terminal { .. } => unreachable!("streaming admin request"),
        Request::OpenWindow { login: _ } => {
            if iroh.is_none() {
                return Err(io::Error::other(
                    "Turn on remote access before opening a pairing window",
                ));
            }
            run_state(app, |s| s.open_window()).await?;
        }
        Request::CloseWindow => app.state.lock().unwrap().close_window(),
        Request::ApprovePending { id, terminal } => {
            run_state(app, move |s| {
                s.approve_pending_with_terminal(&id, terminal)
                    .ok_or_else(|| io::Error::other("That pairing request expired."))
            })
            .await?;
        }
        Request::DenyPending { id } => {
            run_state(app, move |s| {
                s.deny_pending(&id);
                Ok(())
            })
            .await?;
        }
        Request::Iroh { enabled: true } => {
            if iroh.is_none() {
                *iroh = Some(start_iroh(app).await?);
            }
        }
        Request::Iroh { enabled: false } => {
            if let Some(active) = iroh.take() {
                active.stop().await;
            }
            run_state_disk(app, |s| Ok((s.prepare_set_iroh(&None)?, ())), |_, _| {}).await?;
            app.state.lock().unwrap().commit_set_iroh(None);
        }
        Request::Pair { .. }
        | Request::WorkerInvitation { .. }
        | Request::HostInvitation { .. } => {
            if iroh.is_none() {
                return Err(io::Error::other(
                    "Turn on remote access before making an invitation",
                ));
            }
            // `login` only addresses hosts of the previous release.
            let grants = match req {
                Request::Pair {
                    grants, terminal, ..
                } => crate::admin::Grants {
                    terminal: grants.terminal || terminal,
                    ..grants
                },
                Request::HostInvitation { grants } => grants,
                _ => crate::admin::WORKER_HOST,
            };
            pairing = Some(run_state(app, move |s| s.invite(grants)).await?);
        }
        Request::TerminalGrant { id, enabled } => {
            let id_commit = id.clone();
            run_state_disk(
                app,
                move |s| Ok((s.prepare_terminal_grant(&id, enabled)?, ())),
                move |s, _| s.commit_terminal_grant(&id_commit),
            )
            .await?
        }
        Request::ConfirmTerminalStart { enabled } => {
            run_state_disk(
                app,
                move |s| Ok((s.prepare_set_confirm_terminal_start(enabled)?, ())),
                |s, _| s.signal(),
            )
            .await?;
        }
        Request::PairingExpiry { days } => {
            run_state_disk(
                app,
                move |s| Ok((s.prepare_set_inactive_expiry_days(days)?, ())),
                |s, _| s.signal(),
            )
            .await?;
        }
        Request::RenameDevice { id, label } => {
            run_state_disk(
                app,
                move |s| Ok((s.prepare_rename_device(&id, &label)?, ())),
                |_, _| {},
            )
            .await?
        }
        Request::DismissLegacyPairing { id } => {
            run_state_disk(
                app,
                move |s| Ok((s.prepare_dismiss_legacy_pairing(&id)?, ())),
                |_, _| {},
            )
            .await?
        }
        Request::Revoke { id } => {
            let id_commit = id.clone();
            run_state_disk(
                app,
                move |s| Ok((Some(s.prepare_revoke(&id)?), ())),
                move |s, _| s.commit_revoke(&id_commit),
            )
            .await?;
            app.shells.end_denied(&app.state);
        }
    }
    let mut reply = device_reply(app, pairing).await;
    reply.enabled = iroh.is_some();
    reply.iroh_sockets = iroh.as_ref().map(|l| l.sockets()).unwrap_or_default();
    reply.iroh_relay = iroh.as_ref().and_then(|l| l.relay());
    reply.relay = Some(crate::relay::status(app.state.lock().unwrap().dir()));
    reply.host_service = Some(crate::host_service::status_for_reply());
    Ok(reply)
}
/// Every route of the remote API, before the guard of the door it is served on.
fn routes() -> Router<App> {
    Router::new()
        .route(
            "/api/settings",
            post(remote_settings::settings).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/pair", post(pair))
        .route("/api/pair/window", post(pair_window))
        .route("/api/pair/window/poll", post(pair_window_poll))
        .route("/api/pair/window/cancel", post(pair_window_cancel))
        .route("/api/challenge", post(challenge))
        .route("/api/worker-link", post(worker_link))
        .route(
            "/api/host-shell",
            post(crate::host_shell::handle).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/worker-job",
            post(crate::linked_jobs::handle).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/memory/sync",
            post(crate::memory_sync::handle).layer(DefaultBodyLimit::max(
                crate::memory_sync::MAX_SYNC_BODY_BYTES,
            )),
        )
        .route(
            "/api/worker-checkout",
            get(crate::worker_checkout::receiver::upgrade),
        )
        .route(
            "/api/worker-result",
            get(crate::worker_result::transport::upgrade),
        )
        .route(
            "/api/move-reserve",
            post(crate::move_transport::reserve).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/move-stage", get(crate::move_transport::prepare))
        .route(
            "/api/move-activate",
            post(crate::move_transport::activate).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/move-cancel",
            post(crate::move_transport::cancel).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/weather", post(weather::weather))
        .route("/api/operator", get(operator::upgrade))
        .route("/api/socket", get(upgrade))
        .layer(DefaultBodyLimit::max(8192))
}
/// The remote API as served on the host's own key. The transport is already
/// encrypted to this host's key; the guard serves only the API.
pub(crate) fn iroh_router(app: App) -> Router {
    routes()
        .layer(middleware::from_fn(iroh_guard))
        .with_state(app)
        .layer(axum::Extension(ConnectInfo(SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            0,
        )))))
}
async fn device_reply(app: &App, pairing: Option<crate::admin::Pairing>) -> Reply {
    let enrolled = match &app.push_relay {
        Some(service) => service.alert_devices().await,
        None => Vec::new(),
    };
    let state = app.state.lock().unwrap();
    let mut reply = state.reply(pairing);
    for device in &mut reply.devices {
        device.push_alerts = enrolled.contains(&device.id) && state.push_alerts_enabled(&device.id);
    }
    reply
}
fn reported_identity(headers: &HeaderMap) -> ClientIdentity {
    ClientIdentity::new(one(headers, PLATFORM_HEADER), one(headers, VERSION_HEADER))
}
fn one<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}
/// A request that arrived on the host's own key. No header a client sends
/// names its identity: what it may do rests on its device credential and
/// signatures alone. Only the API is served.
async fn iroh_guard(req: HttpRequest<Body>, next: Next) -> Response {
    if !req.uri().path().starts_with("/api/") {
        return DENY.into_response();
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}
const COOKIE: &str = "__Host-ox-device";
fn token(h: &HeaderMap) -> Result<&str, ErrCode> {
    let cookie = one(h, "cookie").ok_or(DENY)?;
    let mut values = cookie
        .split(';')
        .filter_map(|v| v.trim().split_once('='))
        .filter(|(k, _)| *k == COOKIE);
    let token = values.next().ok_or(DENY)?.1;
    if values.next().is_some() {
        return Err(DENY);
    }
    Ok(token)
}
fn device(app: &App, h: &HeaderMap) -> Result<String, ErrCode> {
    let id = paired_identity(app, h)?;
    if app.state.lock().unwrap().device_class(&id) == Some(crate::admin::DeviceClass::Host) {
        return Err(DENY);
    }
    Ok(id)
}
pub(crate) fn paired_identity(app: &App, h: &HeaderMap) -> Result<String, ErrCode> {
    let token = token(h)?;
    app.state.lock().unwrap().identity(token).ok_or(DENY)
}
/// What one pairing request asks to become. `role` names it: a `device` of
/// `kind` phone or desktop, or a `worker` link from host `source`. Requests
/// from older clients name only `class` (`host` for a worker link); it is
/// accepted for one release.
fn enrollment<'a>(
    role: Option<crate::admin::Role>,
    kind: Option<crate::admin::DeviceClass>,
    class: Option<crate::admin::DeviceClass>,
    source: Option<&'a str>,
    client: ClientIdentity,
) -> Result<state::Enrollment<'a>, ErrCode> {
    use crate::admin::{DeviceClass, Role};
    let class = match role {
        Some(Role::Device) => match kind.or(class).unwrap_or_default() {
            DeviceClass::Host => return Err(StatusCode::BAD_REQUEST),
            kind => kind,
        },
        Some(Role::Worker) if kind.is_none() => DeviceClass::Host,
        Some(Role::Worker) => return Err(StatusCode::BAD_REQUEST),
        None if kind.is_some() => return Err(StatusCode::BAD_REQUEST),
        None => class.unwrap_or_default(),
    };
    Ok(state::Enrollment {
        class,
        source,
        client,
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    #[serde(default)]
    role: Option<crate::admin::Role>,
    #[serde(default)]
    kind: Option<crate::admin::DeviceClass>,
    #[serde(default)]
    class: Option<crate::admin::DeviceClass>,
    #[serde(default)]
    source: Option<String>,
    code: String,
    key: String,
    signature: String,
    label: String,
}
async fn pair(
    Extract(app): Extract<App>,
    peer: Option<axum::Extension<iroh_serve::PeerEndpoint>>,
    headers: HeaderMap,
    Json(p): Json<Pair>,
) -> Result<Response, ErrCode> {
    let client = reported_identity(&headers);
    // Validate enrollment fields synchronously before spawning blocking state work.
    let _ = enrollment(p.role, p.kind, p.class, p.source.as_deref(), client.clone())?;
    let peer = peer.map(|axum::Extension(peer)| peer.0);
    let (token, grants, host_name) = run_state(&app, move |state| {
        let enrollment = enrollment(p.role, p.kind, p.class, p.source.as_deref(), client)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid enrollment"))?;
        let grants = state.invitation_grants(&p.code);
        let Some(token) = state.pair(&p.code, &p.key, &p.signature, &p.label, enrollment) else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pairing denied",
            ));
        };
        // Vouched for at the relay's gate from now on.
        if let (Some(peer), Some(id)) = (peer, state.identity(&token)) {
            state.note_endpoint(&id, &peer);
        }
        Ok((token, grants, state.display_name()))
    })
    .await
    .map_err(|_| DENY)?;
    Ok((
        [(
            header::SET_COOKIE,
            format!(
                "{COOKIE}={token}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                state::INACTIVE
            ),
        )],
        Json(json!({"grants": grants, "host_name": host_name})),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowPair {
    #[serde(default)]
    role: Option<crate::admin::Role>,
    #[serde(default)]
    kind: Option<crate::admin::DeviceClass>,
    #[serde(default)]
    class: Option<crate::admin::DeviceClass>,
    #[serde(default)]
    source: Option<String>,
    key: String,
    label: String,
}
/// Ask to enrol through an open pairing window. The operator opened the
/// window on this host and decides the request, with the role it names.
async fn pair_window(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Json(p): Json<WindowPair>,
) -> Result<Response, ErrCode> {
    let enrollment = enrollment(
        p.role,
        p.kind,
        p.class,
        p.source.as_deref(),
        reported_identity(&headers),
    )?;
    let request = app
        .state
        .lock()
        .unwrap()
        .request_window(&p.key, &p.label, enrollment)
        .ok_or(DENY)?;
    // Accepted by the host, not by the operator: the device waits for the
    // decision on this host and collects its credential from the poll.
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"request": request.id, "expires_at": request.expires_at})),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowPoll {
    request: String,
}
/// The waiting device's own view of its request. The request id is its
/// secret, so no cookie is needed yet.
async fn pair_window_poll(
    Extract(app): Extract<App>,
    Json(p): Json<WindowPoll>,
) -> Result<Response, ErrCode> {
    let state = app.state.lock().unwrap().poll_window(&p.request);
    match state {
        state::PollState::Pending => Ok(StatusCode::ACCEPTED.into_response()),
        state::PollState::Approved(token) => Ok((
            [(
                header::SET_COOKIE,
                format!(
                    "{COOKIE}={token}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                    state::INACTIVE
                ),
            )],
            StatusCode::NO_CONTENT,
        )
            .into_response()),
        state::PollState::Unknown => Err(DENY),
    }
}
/// The asking device stopped waiting; its request id is its own secret.
async fn pair_window_cancel(Extract(app): Extract<App>, Json(p): Json<WindowPoll>) -> StatusCode {
    let request = p.request;
    let _ = run_state(&app, move |state| {
        state.cancel_window(&request);
        Ok(())
    })
    .await;
    StatusCode::NO_CONTENT
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    purpose: Purpose,
}
async fn challenge(
    Extract(app): Extract<App>,
    peer: Option<axum::Extension<iroh_serve::PeerEndpoint>>,
    h: HeaderMap,
    Json(c): Json<Challenge>,
) -> Result<Response, ErrCode> {
    let id = paired_identity(&app, &h)?;
    if let Some(axum::Extension(peer)) = peer {
        note_endpoint(&app, &id, &peer.0).await;
    }
    let mut s = app.state.lock().unwrap();
    if !s.alive(&id) {
        return Err(DENY);
    }
    if (s.device_class(&id) == Some(crate::admin::DeviceClass::Host))
        != (c.purpose == Purpose::Worker)
    {
        return Err(DENY);
    }
    let terminal = s.terminal_generation(&id).is_some();
    if c.purpose == Purpose::Terminal && !terminal {
        return Err(DENY);
    }
    let nonce = s
        .challenge(&id, c.purpose, Some(reported_identity(&h)))
        .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
    let cookie = format!(
        "{COOKIE}={}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        token(&h)?,
        state::INACTIVE
    );
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(json!({"nonce":nonce,"vapid":null,"terminal":terminal})),
    )
        .into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub nonce: String,
    pub signature: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerEnvelope {
    proof: Proof,
    request: String,
}

async fn worker_link(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Json(body): Json<WorkerEnvelope>,
) -> Result<Json<serde_json::Value>, ErrCode> {
    let id = paired_identity(&app, &headers)?;
    #[derive(Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
    enum Call {
        Info,
        Inventory {
            project: Option<String>,
            #[serde(default)]
            fresh: bool,
        },
        Maintenance {
            request: crate::maintenance::Request,
        },
        RevokeSelf,
    }
    let call = serde_json::from_str(&body.request).map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Call::Maintenance { request } = call {
        let slot = app
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let (dir, source, check) = {
            let mut state = app.state.lock().unwrap();
            if !state.prove_worker(&id, &body.proof.nonce, &body.proof.signature, &body.request) {
                return Err(DENY);
            }
            let grant = state.worker_grant(&id).ok_or(DENY)?;
            let check = if matches!(request, crate::maintenance::Request::CheckProject { .. }) {
                let rule = state
                    .project_check(&id)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .ok_or(DENY)?;
                let target = state
                    .host_id()
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                Some((rule, target))
            } else {
                if !state
                    .cleanup_access(&grant.source)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                {
                    return Err(DENY);
                }
                None
            };
            (state.maintenance_state_dir(), grant.source.clone(), check)
        };
        if let (crate::maintenance::Request::CheckProject { id: run }, Some((rule, target))) =
            (request, check)
        {
            let projects = crate::project_check::projects(&app, &target)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            if !projects.contains(&rule) {
                return Ok(Json(json!({"status":"project_or_isolation_unavailable"})));
            }
            let value = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                {
                    let state = app.state.lock().unwrap();
                    if state.worker_grant(&id).is_none()
                        || state
                            .project_check(&id)
                            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                            .as_ref()
                            != Some(&rule)
                    {
                        return Err(DENY);
                    }
                }
                Ok(crate::project_check::run(&dir, &source, run, &rule)
                    .unwrap_or_else(|_| json!({"status":"check_outcome"})))
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            return Ok(Json(value));
        }
        let value = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            crate::maintenance::execute(&dir, &source, request).unwrap_or_else(|error| {
                let status = match error.kind() {
                    io::ErrorKind::Unsupported => "unsupported",
                    io::ErrorKind::WouldBlock => "busy",
                    _ => "check_outcome",
                };
                json!({"status":status})
            })
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        return Ok(Json(value));
    }
    let revoke_self = {
        let mut state = app.state.lock().unwrap();
        if !state.prove_worker(&id, &body.proof.nonce, &body.proof.signature, &body.request) {
            return Err(DENY);
        }
        match call {
            Call::Inventory { project, fresh } => Some((project, fresh)),
            Call::Info => {
                let profile = state
                    .host_profile(None)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                return Ok(Json(
                    json!({"id":state.host_id().map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?, "name":profile.name, "labels":profile.labels,
                "policy":state.mode_policy(None).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?, "grant":state.worker_grant(&id)}),
                ));
            }
            Call::RevokeSelf => None,
            Call::Maintenance { .. } => unreachable!("answered outside the state lock"),
        }
    };
    let Some((project, fresh)) = revoke_self else {
        let revoke_id = id.clone();
        let commit_id = id.clone();
        run_state_disk(
            &app,
            move |state| Ok((Some(state.prepare_revoke(&revoke_id)?), ())),
            move |state, _| state.commit_revoke(&commit_id),
        )
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        return Ok(Json(json!({"revoked":true})));
    };
    if project.as_ref().is_some_and(|id| {
        id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _slot = app
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let inventory = crate::inventory::local(&app, project, fresh)
        .await
        .map_err(|e| match e.kind() {
            io::ErrorKind::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        })?;
    let isolated = tokio::task::spawn_blocking(crate::project_check::available)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let state = app.state.lock().unwrap();
    let grant = state.worker_grant(&id).ok_or(DENY)?;
    if inventory.host.id.as_deref()
        != Some(
            &state
                .host_id()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Json(
        crate::inventory::report(
            inventory,
            grant.clone(),
            state
                .host_use(&grant.source)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            crate::maintenance::package_store().is_some()
                && state
                    .cleanup_access(&grant.source)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            state.host_pause(&id),
            if isolated {
                state
                    .project_check(&id)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .map(|rule| rule.label)
            } else {
                None
            },
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}
async fn upgrade(
    Extract(app): Extract<App>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ErrCode> {
    let id = device(&app, &h)?;
    let slot = app
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    use crate::stream_compression::{HEADER, ZSTD};
    let compressed = h.get(HEADER).is_some_and(|v| v == ZSTD);
    let mut response = ws
        .max_frame_size(crate::bridge::MAX_CLIENT_MESSAGE_BYTES)
        .max_message_size(crate::bridge::MAX_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            bridge::session(app, id, socket, compressed).await
        });
    if compressed {
        response
            .headers_mut()
            .insert(HEADER, axum::http::HeaderValue::from_static(ZSTD));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod live {
        use super::super::*;
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        use p256::{
            ecdsa::{Signature, SigningKey, signature::Signer},
            elliptic_curve::rand_core::OsRng,
        };
        use tokio::net::TcpStream;

        /// The address the harness records as the host key. Requests reach the
        /// same router over loopback TCP instead of a QUIC stream.
        pub(super) fn origin() -> String {
            format!("{}{}", crate::pairing::IROH_SCHEME, "b".repeat(64))
        }
        pub(super) const HOST: &str = "host.invalid";

        /// The remote API router served on loopback TCP, as the key listener
        /// serves it on each QUIC stream.
        pub(super) struct Served {
            stop: Option<tokio::sync::oneshot::Sender<()>>,
        }
        impl Drop for Served {
            fn drop(&mut self) {
                if let Some(stop) = self.stop.take() {
                    let _ = stop.send(());
                }
            }
        }
        pub(super) async fn serve_api(app: App) -> (SocketAddr, Served) {
            let tcp = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let addr = tcp.local_addr().unwrap();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(async move {
                let _ = axum::serve(tcp, iroh_router(app))
                    .with_graceful_shutdown(async move {
                        let _ = stopped.await;
                    })
                    .await;
            });
            (addr, Served { stop: Some(stop) })
        }

        pub(super) struct Live {
            _dir: tempfile::TempDir,
            pub app: App,
            pub addr: SocketAddr,
            pub key: SigningKey,
            pub cookie: String,
            pub id: String,
            pub host_connected: tokio::sync::mpsc::UnboundedReceiver<UnixStream>,
            _listener: Served,
        }
        impl Live {
            pub(super) fn state_dir(&self) -> &std::path::Path {
                self._dir.path()
            }
        }
        fn sign(key: &SigningKey, message: &str) -> String {
            let sig: Signature = key.sign(message.as_bytes());
            B64.encode(sig.to_bytes())
        }
        /// A real remote listener in front of a silent stand-in session host, with one paired device.
        pub(super) async fn start() -> Live {
            start_with_moves(None).await
        }

        pub(super) async fn start_with_moves(
            moves: Option<crate::move_transport::Receiver>,
        ) -> Live {
            start_with_dispatch(moves, None).await
        }

        pub(super) async fn start_with_dispatch(
            moves: Option<crate::move_transport::Receiver>,
            jobs: Option<crate::linked_jobs::Dispatch>,
        ) -> Live {
            let dir = tempfile::tempdir().unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let mut state = State::load(dir.path()).unwrap();
            state.set_iroh(Some(origin())).unwrap();
            let key = SigningKey::random(&mut OsRng);
            let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
            let invite = state.invite(crate::admin::Grants::DEVICE).unwrap();
            let code = invite.url.split_once("#pair=").unwrap().1;
            let cookie = state
                .pair(
                    code,
                    &public,
                    &sign(&key, code),
                    "Phone",
                    crate::admin::DeviceClass::Phone,
                )
                .unwrap();
            let id = state.identity(&cookie).unwrap();
            let socket = dir.path().join("host.sock");
            let host = UnixListener::bind(&socket).unwrap();
            let (tx, host_connected) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move {
                while let Ok((stream, _)) = host.accept().await {
                    let _ = tx.send(stream);
                }
            });
            let app = App {
                jobs,
                moves,
                state: Arc::new(Mutex::new(state)),
                host: Arc::new(socket),
                slots: Arc::new(Semaphore::new(4)),
                inventory: Default::default(),
                discovered: Default::default(),
                terminals: Default::default(),
                shells: Default::default(),
                push_relay: Some(Arc::new(crate::push_relay::service::Service::new(
                    dir.path().to_path_buf(),
                ))),
            };
            let (addr, listener) = serve_api(app.clone()).await;
            Live {
                _dir: dir,
                app,
                addr,
                key,
                cookie,
                id,
                host_connected,
                _listener: listener,
            }
        }

        pub(super) fn pair_worker(live: &Live, source: &str, target: &str) -> String {
            fs::write(live._dir.path().join("host-id"), target).unwrap();
            let mut state = live.app.state.lock().unwrap();
            let code = state
                .invite(crate::access::WORKER_HOST)
                .unwrap()
                .short_code
                .unwrap();
            let public = B64.encode(live.key.verifying_key().to_encoded_point(false).as_bytes());
            state
                .pair(
                    &code,
                    &public,
                    &sign(&live.key, &format!("{code}.host.{source}")),
                    "Source host",
                    state::Enrollment {
                        class: crate::admin::DeviceClass::Host,
                        client: Default::default(),
                        source: Some(source),
                    },
                )
                .unwrap()
        }

        /// Pair one more device of `class` with the same key, and
        /// return its cookie and device id.
        pub(super) fn pair_device(
            live: &Live,
            class: crate::admin::DeviceClass,
        ) -> (String, String) {
            let mut state = live.app.state.lock().unwrap();
            let code = state
                .invite(crate::admin::Grants::DEVICE)
                .unwrap()
                .url
                .split_once("#pair=")
                .unwrap()
                .1
                .to_owned();
            let public = B64.encode(live.key.verifying_key().to_encoded_point(false).as_bytes());
            let cookie = state
                .pair(
                    &code,
                    &public,
                    &sign(&live.key, &code),
                    "Second device",
                    class,
                )
                .unwrap();
            let id = state.identity(&cookie).unwrap();
            (cookie, id)
        }

        /// A signed settings envelope for `device` and one request text.
        pub(super) fn settings_body(live: &Live, device: &str, request: &str) -> String {
            use sha2::{Digest, Sha256};

            let nonce = live
                .app
                .state
                .lock()
                .unwrap()
                .challenge(device, Purpose::Settings, None)
                .unwrap();
            let digest = B64.encode(Sha256::digest(request.as_bytes()));
            let signature = sign(&live.key, &format!("{nonce}.{digest}"));
            json!({"request": request, "proof": {"nonce": nonce, "signature": signature}})
                .to_string()
        }

        /// Write the optional relay configuration with the private mode the
        /// loader requires.
        pub(super) fn write_relay_config(live: &Live) {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;

            let path = live.state_dir().join("mobile-push-relay.json");
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
                .unwrap();
            file.write_all(
                json!({
                    "origin": "https://relay.example",
                    "credential": B64.encode([7u8; 32]),
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        }

        pub(super) fn signed_move(live: &Live, device: &str, request: &str) -> String {
            use sha2::{Digest, Sha256};

            let nonce = live
                .app
                .state
                .lock()
                .unwrap()
                .challenge(device, Purpose::Worker, None)
                .unwrap();
            let digest = B64.encode(Sha256::digest(request.as_bytes()));
            let signature = sign(&live.key, &format!("{nonce}.{digest}"));
            json!({"request": request, "proof": {"nonce": nonce, "signature": signature}})
                .to_string()
        }
        pub(super) struct Req<'a> {
            pub method: &'a str,
            pub path: &'a str,
            pub host: &'a str,
            pub cookie: Option<&'a str>,
            pub extra: &'a [(&'a str, &'a str)],
            pub body: &'a str,
        }
        impl Default for Req<'_> {
            fn default() -> Self {
                Req {
                    method: "GET",
                    path: "/",
                    host: HOST,
                    cookie: None,
                    extra: &[],
                    body: "",
                }
            }
        }
        /// Send a raw HTTP/1.1 request the way one stream on the host key
        /// carries it, and return the status.
        pub(super) async fn send(addr: SocketAddr, r: Req<'_>, close: bool) -> (u16, TcpStream) {
            let mut text = format!(
                "{} {} HTTP/1.1\r\nhost: {}\r\norigin: {}\r\n",
                r.method,
                r.path,
                r.host,
                origin()
            );
            if let Some(cookie) = r.cookie {
                text += &format!("cookie: __Host-ox-device={cookie}\r\n");
            }
            for (k, v) in r.extra {
                text += &format!("{k}: {v}\r\n");
            }
            if !r.body.is_empty() {
                text += &format!(
                    "content-type: application/json\r\ncontent-length: {}\r\n",
                    r.body.len()
                );
            }
            if close {
                text += "connection: close\r\n";
            }
            text += "\r\n";
            text += r.body;
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(text.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8];
                if stream.read(&mut byte).await.unwrap() == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head);
            let status = head
                .split(' ')
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            (status, stream)
        }
        pub(super) fn proof(live: &Live) -> String {
            let nonce = live
                .app
                .state
                .lock()
                .unwrap()
                .challenge(&live.id, Purpose::Connect, None)
                .unwrap();
            json!({"nonce": nonce, "signature": sign(&live.key, &nonce)}).to_string()
        }
        /// One masked client text frame.
        pub(super) fn text_frame(payload: &str) -> Vec<u8> {
            let mask = [0x1b, 0x2c, 0x3d, 0x4e];
            let mut out = vec![0x81];
            let len = payload.len();
            if len < 126 {
                out.push(0x80 | len as u8);
            } else {
                out.push(0x80 | 126);
                out.extend_from_slice(&(len as u16).to_be_bytes());
            }
            out.extend_from_slice(&mask);
            out.extend(payload.bytes().enumerate().map(|(i, b)| b ^ mask[i % 4]));
            out
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn signed_linked_routine_requests_require_the_owners_grant() {
        use crate::{
            client,
            linked_jobs::{JobRequest, Operation},
        };
        use ox_desk_core::{modes::Level, routines::RoutineRequest};
        const SOURCE: &str = "11111111-1111-4111-8111-111111111111";
        const TARGET: &str = "22222222-2222-4222-8222-222222222222";
        let live = live::start_with_dispatch(
            None,
            Some(Arc::new(|job| {
                assert!(job.grant()?.may_manage_routines);
                assert!(job.project.as_os_str().is_empty());
                match &job.request.operation {
                    Operation::Routine {
                        request: RoutineRequest::List { project },
                        repository,
                        ..
                    } => {
                        assert_eq!(project.as_deref(), Some("project-a"));
                        assert_eq!(repository.as_deref(), Some("repository-a"));
                    }
                    op => panic!("unexpected operation: {op:?}"),
                }
                Ok(json!({"owner": TARGET}))
            })),
        )
        .await;
        fs::write(live.state_dir().join("host-id"), TARGET).unwrap();
        let (origin, listener) = key_listener(&live).await;
        let invite = live
            .app
            .state
            .lock()
            .unwrap()
            .invite(crate::access::WORKER_HOST)
            .unwrap();
        let invitation = client::Invitation::parse(&invite.url, "").unwrap();
        let credential = client::register_as(invitation, "Source host", Some(SOURCE))
            .await
            .unwrap();
        let link = client::PairedClient::new(&origin, &credential).unwrap();
        let device = live.app.state.lock().unwrap().reply(None).worker_hosts[0]
            .id
            .clone();
        let mut request = JobRequest {
            source: SOURCE.into(),
            target: TARGET.into(),
            job: 1,
            acknowledged: 0,
            request_id: "ddcba183-5073-4e9a-9825-e8730784ce5e".into(),
            operation: Operation::Routine {
                request: RoutineRequest::List {
                    project: Some("project-a".into()),
                },
                repository: Some("repository-a".into()),
                agent: "agent:fixture".into(),
                level: Level::Read,
                routine_gates: false,
                multi_stage_routines: false,
                unverified_level: false,
            },
        };
        let call = |body| {
            link.post(
                "worker-job",
                body,
                "Routine access is denied.",
                std::time::Duration::from_secs(10),
            )
        };
        async fn sign(link: &client::PairedClient, job: &JobRequest) -> serde_json::Value {
            let request = serde_json::to_string(job).unwrap();
            let proof = link.proof("worker", Some(&request)).await.unwrap();
            json!({"request":request,"proof":proof})
        }
        let denied = sign(&link, &request).await;
        assert_eq!(
            call(denied).await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        {
            let mut state = live.app.state.lock().unwrap();
            let before = state.worker_grant(&device).unwrap().clone();
            state.routine_access(&device, &before, true).unwrap();
        }
        let approved = sign(&link, &request).await;
        let result: crate::linked_jobs::JobResult =
            serde_json::from_value(call(approved.clone()).await.unwrap()).unwrap();
        assert_eq!(result.unwrap()["owner"], TARGET);
        assert_eq!(
            call(approved).await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied,
            "the proof is single use"
        );
        request.source = "33333333-3333-4333-8333-333333333333".into();
        let wrong_source = sign(&link, &request).await;
        assert_eq!(
            call(wrong_source).await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        listener.stop().await;
    }

    #[tokio::test]
    async fn signed_move_routes_require_destination_permission_and_an_exact_reservation() {
        use crate::{
            move_manifest::{CHECKOUT, FileSpec, Manifest, PLAN, TRANSCRIPT},
            move_transport::{Cancellation, Incoming, Offer, Reservation},
            state::move_staging::send_files_for_prepare,
            worker_checkout::connection::Connection,
        };
        use live::{HOST, Req, origin, send, signed_move};
        use sha2::{Digest, Sha256};
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::net::TcpStream;
        use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

        const SOURCE: &str = "74b2c731-b9f0-4b05-8672-3c42062b190a";
        const TARGET: &str = "06f2bbe4-12bb-4243-ab20-657f19c02d36";
        const TRANSFER: &str = "ddcba183-5073-4e9a-9825-e8730784ce5e";
        const PLAN_JSON: &str = r#"{"session":"original"}"#;
        let prepared = Arc::new(AtomicBool::new(false));
        let marker = prepared.clone();
        let receiver = Arc::new(move |request| match request {
            Incoming::Reserve(plan) => {
                assert_eq!(plan.proposal, "fixture proposal");
                Ok(json!(PLAN_JSON))
            }
            Incoming::Prepare(staged) => {
                assert_eq!(staged.offer.transfer, TRANSFER);
                assert_eq!(
                    staged.expected_plan,
                    Some(Sha256::digest(PLAN_JSON.as_bytes()).into())
                );
                marker.store(true, Ordering::SeqCst);
                Ok(json!({"native": "studio"}))
            }
            Incoming::Activate(activation) => activation.commit(|source, transfer, _, commit| {
                assert_eq!((source, transfer), (SOURCE, TRANSFER));
                if !marker.load(Ordering::SeqCst) || commit != json!({"native": "studio"}) {
                    return Err(io::Error::other(
                        "The destination has not prepared this writer.",
                    ));
                }
                Ok(json!({"ready": true}))
            }),
            Incoming::Cancel(cancellation) => cancellation.cancel(|_| {
                Err::<serde_json::Value, _>(io::Error::other(
                    "The destination already accepted the move.",
                ))
            }),
        });
        let live = live::start_with_moves(Some(receiver)).await;
        let cookie = live::pair_worker(&live, SOURCE, TARGET);
        let device = live.app.state.lock().unwrap().identity(&cookie).unwrap();
        let reserve = serde_json::to_string(&Reservation {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            proposal: "fixture proposal".into(),
        })
        .unwrap();
        let post = |path, body| Req {
            method: "POST",
            path,
            cookie: Some(&cookie),
            body,
            ..Req::default()
        };
        // A new link accepts moves. The destination opts out first.
        {
            let mut state = live.app.state.lock().unwrap();
            let before = state.worker_grant(&device).unwrap().clone();
            state
                .edit_worker(
                    &device,
                    &before,
                    before.may_launch,
                    before.ceiling,
                    None,
                    Some(false),
                )
                .unwrap();
        }
        let denied = signed_move(&live, &device, &reserve);
        assert_eq!(
            send(live.addr, post("/api/move-reserve", &denied), true)
                .await
                .0,
            403
        );
        {
            let mut state = live.app.state.lock().unwrap();
            let before = state.worker_grant(&device).unwrap().clone();
            state
                .edit_worker(&device, &before, false, before.ceiling, None, Some(true))
                .unwrap();
        }
        let approved = signed_move(&live, &device, &reserve);
        let (status_ok, mut reserve_stream) =
            send(live.addr, post("/api/move-reserve", &approved), true).await;
        assert_eq!(status_ok, 200);
        let mut reserve_body = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut reserve_stream, &mut reserve_body)
            .await
            .unwrap();
        let reserve_json: serde_json::Value = serde_json::from_str(&reserve_body).unwrap();
        assert_eq!(reserve_json["allow_memory_transfer"], json!(true));
        assert_eq!(
            reserve_json["capabilities"],
            json!([
                crate::move_manifest::PORTABLE_MOVE_CAPABILITY,
                crate::move_manifest::PORTABLE_MOVE_MEMORY_CAPABILITY,
            ])
        );
        assert_eq!(
            send(live.addr, post("/api/move-reserve", &approved), true)
                .await
                .0,
            403
        );
        // When `may_accept_moves` is true and `may_sync_memory` is false, `/api/move-reserve`
        // still permits the session move (`portable_task_v1`) while omitting `portable_task_memory_v1`.
        {
            let mut state = live.app.state.lock().unwrap();
            let before = state.worker_grant(&device).unwrap().clone();
            state
                .edit_worker(
                    &device,
                    &before,
                    before.may_launch,
                    before.ceiling,
                    Some(false),
                    Some(true),
                )
                .unwrap();
        }
        let reserve_no_mem = serde_json::to_string(&Reservation {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: "22222222-2222-4222-8222-222222222222".into(),
            proposal: "fixture proposal".into(),
        })
        .unwrap();
        let approved_no_mem = signed_move(&live, &device, &reserve_no_mem);
        let (no_mem_status, mut no_mem_stream) =
            send(live.addr, post("/api/move-reserve", &approved_no_mem), true).await;
        assert_eq!(no_mem_status, 200);
        let mut no_mem_body = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut no_mem_stream, &mut no_mem_body)
            .await
            .unwrap();
        let no_mem_json: serde_json::Value = serde_json::from_str(&no_mem_body).unwrap();
        assert_eq!(no_mem_json["allow_memory_transfer"], json!(false));
        assert_eq!(
            no_mem_json["capabilities"],
            json!([crate::move_manifest::PORTABLE_MOVE_CAPABILITY])
        );

        let files = tempfile::tempdir().unwrap();
        let spec = |name: &str, data: &[u8]| {
            fs::write(files.path().join(name), data).unwrap();
            FileSpec {
                bytes: data.len() as u64,
                sha256: Sha256::digest(data).into(),
            }
        };
        let offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: Manifest {
                plan: spec(PLAN, PLAN_JSON.as_bytes()),
                transcript: spec(TRANSCRIPT, b"conversation"),
                checkout: spec(CHECKOUT, b"project"),
                portable_task: None,
                portable_task_has_memories: false,
            },
        };
        let commit = json!({"offer": offer, "commit": {"native": "studio"}}).to_string();
        let early_commit = signed_move(&live, &device, &commit);
        assert_eq!(
            send(live.addr, post("/api/move-activate", &early_commit), true)
                .await
                .0,
            403
        );

        let mut request = format!("ws://{HOST}/api/move-stage")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", origin().parse().unwrap());
        request.headers_mut().insert(
            "cookie",
            format!("__Host-ox-device={cookie}").parse().unwrap(),
        );
        let (socket, _) =
            tokio_tungstenite::client_async(request, TcpStream::connect(live.addr).await.unwrap())
                .await
                .unwrap();
        let mut socket = Connection::open(socket);
        socket
            .send(Message::Text(
                signed_move(&live, &device, &serde_json::to_string(&offer).unwrap()).into(),
            ))
            .await
            .unwrap();
        let receipt: serde_json::Value = send_files_for_prepare(&mut socket, &offer, files.path())
            .await
            .unwrap();
        assert_eq!(receipt, json!({"native": "studio"}));
        assert!(prepared.load(Ordering::SeqCst));
        let final_commit = signed_move(&live, &device, &commit);
        let (status, mut response) =
            send(live.addr, post("/api/move-activate", &final_commit), true).await;
        assert_eq!(status, 200);
        let mut body = String::new();
        response.read_to_string(&mut body).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            json!({"receipt": {"ready": true}})
        );
        let cancelled = serde_json::to_string(&Cancellation {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            cancelled_plan: PLAN_JSON.into(),
        })
        .unwrap();
        let cancelled = signed_move(&live, &device, &cancelled);
        let (_, mut response) = send(live.addr, post("/api/move-cancel", &cancelled), true).await;
        body.clear();
        response.read_to_string(&mut body).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            json!({"error": "The destination already accepted the move."})
        );
        let retry = signed_move(&live, &device, &commit);
        assert_eq!(
            send(live.addr, post("/api/move-activate", &retry), true)
                .await
                .0,
            200
        );
    }

    #[tokio::test]
    async fn revoking_may_sync_memory_after_move_reserve_rejects_memory_uploads_and_accepts_rebuilt_memory_free_sidecar()
     {
        use crate::{
            move_manifest::{
                CHECKOUT, FileSpec, Manifest, PLAN, PORTABLE_MOVE_CAPABILITY,
                PORTABLE_MOVE_MEMORY_CAPABILITY, PORTABLE_TASK, TRANSCRIPT,
                is_memory_sharing_disabled_error,
            },
            move_transport::{Incoming, Offer, Reservation},
            state::move_staging::send_files_for_prepare,
            worker_checkout::connection::Connection,
        };
        use live::{HOST, Req, origin, send, signed_move};
        use sha2::{Digest, Sha256};
        use tokio::io::AsyncReadExt as _;
        use tokio::net::TcpStream;
        use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

        const SOURCE: &str = "74b2c731-b9f0-4b05-8672-3c42062b190a";
        const TARGET: &str = "06f2bbe4-12bb-4243-ab20-657f19c02d36";
        const TRANSFER: &str = "33333333-4444-4555-8666-777777777777";
        const PLAN_JSON: &str = r#"{"session":"after-turn-revoked-memory"}"#;
        const SECRET: &[u8] = b"WIRE_REVOKED_MEMORY_PAYLOAD";

        fn tree_has_bytes(root: &std::path::Path, needle: &[u8]) -> bool {
            let Ok(entries) = fs::read_dir(root) else {
                return false;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(ft) = entry.file_type()
                    && ((ft.is_dir() && tree_has_bytes(&path, needle))
                        || (ft.is_file()
                            && fs::read(&path)
                                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))))
                {
                    return true;
                }
            }
            false
        }

        let receiver = Arc::new(move |request| match request {
            Incoming::Reserve(_) => Ok(json!(PLAN_JSON)),
            Incoming::Prepare(staged) => {
                let sidecar =
                    fs::read_to_string(staged.plan.parent().unwrap().join(PORTABLE_TASK))?;
                assert!(
                    !sidecar.contains("WIRE_REVOKED_MEMORY_PAYLOAD"),
                    "memory payload leaked into Prepare receiver: {sidecar}"
                );
                Ok(json!({"native": "studio-clean"}))
            }
            Incoming::Activate(activation) => {
                activation.commit_with_grant(|source, transfer, _, may_sync_memory, _| {
                    assert_eq!((source, transfer), (SOURCE, TRANSFER));
                    assert!(!may_sync_memory);
                    Ok(json!({"ready": true, "may_sync_memory": may_sync_memory}))
                })
            }
            Incoming::Cancel(_) => Ok(json!({"cancelled": true})),
        });

        let live = live::start_with_moves(Some(receiver)).await;
        let cookie = live::pair_worker(&live, SOURCE, TARGET);
        let device = live.app.state.lock().unwrap().identity(&cookie).unwrap();
        let post = |path, body| Req {
            method: "POST",
            path,
            cookie: Some(&cookie),
            body,
            ..Req::default()
        };

        // 1. Reserve while `may_sync_memory` is true.
        let reserve = serde_json::to_string(&Reservation {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            proposal: "after-turn proposal".into(),
        })
        .unwrap();
        let signed_res = signed_move(&live, &device, &reserve);
        let (res_status, mut res_stream) =
            send(live.addr, post("/api/move-reserve", &signed_res), true).await;
        assert_eq!(res_status, 200);
        let mut res_body = String::new();
        res_stream.read_to_string(&mut res_body).await.unwrap();
        let res_json: serde_json::Value = serde_json::from_str(&res_body).unwrap();
        assert_eq!(res_json["allow_memory_transfer"], json!(true));
        assert_eq!(
            res_json["capabilities"],
            json!([PORTABLE_MOVE_CAPABILITY, PORTABLE_MOVE_MEMORY_CAPABILITY])
        );

        // 2. Operator disables `may_sync_memory` on the destination link while the move waits.
        {
            let mut state = live.app.state.lock().unwrap();
            let before = state.worker_grant(&device).unwrap().clone();
            state
                .edit_worker(
                    &device,
                    &before,
                    before.may_launch,
                    before.ceiling,
                    Some(false),
                    Some(true),
                )
                .unwrap();
        }

        // 2a. Live `/api/worker-link` `info` query (used by `Sender::may_sync_memory` before
        //     packaging) immediately reflects `grant.may_sync_memory == false`.
        let info_call = json!({"action": "info"}).to_string();
        let signed_info = signed_move(&live, &device, &info_call);
        let (info_status, mut info_stream) =
            send(live.addr, post("/api/worker-link", &signed_info), true).await;
        assert_eq!(info_status, 200);
        let mut info_body = String::new();
        info_stream.read_to_string(&mut info_body).await.unwrap();
        let info_json: serde_json::Value = serde_json::from_str(&info_body).unwrap();
        let parsed_grant: crate::admin::WorkerGrant =
            serde_json::from_value(info_json["grant"].clone()).unwrap();
        assert!(!parsed_grant.may_sync_memory);
        assert_ne!(info_json["grant"]["may_sync_memory"], json!(true));

        // 2b. A stale sender attempting `/api/move-stage` with a memory-bearing sidecar is
        //     rejected before writing any memory payload to destination storage.
        let with_mem_dir = tempfile::tempdir().unwrap();
        let write_spec = |dir: &std::path::Path, name: &str, data: &[u8]| {
            fs::write(dir.join(name), data).unwrap();
            FileSpec {
                bytes: data.len() as u64,
                sha256: Sha256::digest(data).into(),
            }
        };
        let sidecar_with_mem = br#"{"schema_version":1,"objective":"After turn","memories":[{"id":"m1","text":"WIRE_REVOKED_MEMORY_PAYLOAD"}]}"#;
        let stale_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: Manifest {
                plan: write_spec(with_mem_dir.path(), PLAN, PLAN_JSON.as_bytes()),
                transcript: write_spec(with_mem_dir.path(), TRANSCRIPT, b"conversation"),
                checkout: write_spec(with_mem_dir.path(), CHECKOUT, b"project"),
                portable_task: Some(write_spec(
                    with_mem_dir.path(),
                    PORTABLE_TASK,
                    sidecar_with_mem,
                )),
                portable_task_has_memories: true,
            },
        };

        let open_ws = || async {
            let mut req = format!("ws://{HOST}/api/move-stage")
                .into_client_request()
                .unwrap();
            req.headers_mut()
                .insert("origin", origin().parse().unwrap());
            req.headers_mut().insert(
                "cookie",
                format!("__Host-ox-device={cookie}").parse().unwrap(),
            );
            let (ws, _) =
                tokio_tungstenite::client_async(req, TcpStream::connect(live.addr).await.unwrap())
                    .await
                    .unwrap();
            Connection::open(ws)
        };

        let mut ws1 = open_ws().await;
        ws1.send(Message::Text(
            signed_move(
                &live,
                &device,
                &serde_json::to_string(&stale_offer).unwrap(),
            )
            .into(),
        ))
        .await
        .unwrap();
        let stale_err = send_files_for_prepare::<serde_json::Value>(
            &mut ws1,
            &stale_offer,
            with_mem_dir.path(),
        )
        .await
        .expect_err("stale memory-bearing upload must be rejected over /api/move-stage");
        assert!(
            is_memory_sharing_disabled_error(&stale_err),
            "unexpected error: {stale_err}"
        );
        assert!(
            !tree_has_bytes(live.state_dir(), SECRET),
            "zero memory bytes may reach destination disk when may_sync_memory is revoked"
        );

        // 3. Sender rebuilds sidecar without memories on the SAME reserved `TRANSFER` and
        //    completes `/api/move-stage` + `/api/move-activate` cleanly!
        let no_mem_dir = tempfile::tempdir().unwrap();
        let sidecar_no_mem = br#"{"schema_version":1,"objective":"After turn","memories":[],"withheld_unshared_memories":1,"memory_transfer_disabled":true}"#;
        let clean_offer = Offer {
            source: SOURCE.into(),
            target: TARGET.into(),
            transfer: TRANSFER.into(),
            manifest: Manifest {
                plan: write_spec(no_mem_dir.path(), PLAN, PLAN_JSON.as_bytes()),
                transcript: write_spec(no_mem_dir.path(), TRANSCRIPT, b"conversation"),
                checkout: write_spec(no_mem_dir.path(), CHECKOUT, b"project"),
                portable_task: Some(write_spec(no_mem_dir.path(), PORTABLE_TASK, sidecar_no_mem)),
                portable_task_has_memories: false,
            },
        };
        let mut ws2 = open_ws().await;
        ws2.send(Message::Text(
            signed_move(
                &live,
                &device,
                &serde_json::to_string(&clean_offer).unwrap(),
            )
            .into(),
        ))
        .await
        .unwrap();
        let receipt: serde_json::Value =
            send_files_for_prepare(&mut ws2, &clean_offer, no_mem_dir.path())
                .await
                .unwrap();
        assert_eq!(receipt, json!({"native": "studio-clean"}));
        assert!(!tree_has_bytes(live.state_dir(), SECRET));

        let commit =
            json!({"offer": clean_offer, "commit": {"native": "studio-clean"}}).to_string();
        let signed_commit = signed_move(&live, &device, &commit);
        let (act_status, mut act_resp) =
            send(live.addr, post("/api/move-activate", &signed_commit), true).await;
        assert_eq!(act_status, 200);
        let mut act_body = String::new();
        act_resp.read_to_string(&mut act_body).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&act_body).unwrap(),
            json!({"receipt": {"ready": true, "may_sync_memory": false}})
        );
        assert!(!tree_has_bytes(live.state_dir(), SECRET));

        // 4. Exercise `Sender::may_sync_memory` over the real iroh host-key transport before and
        //    after toggling `may_sync_memory`.
        let (iroh_origin, listener) = key_listener(&live).await;
        let invite = live
            .app
            .state
            .lock()
            .unwrap()
            .invite(crate::admin::WORKER_HOST)
            .unwrap();
        let invitation = crate::client::Invitation::parse(invite.sharing_url(), "").unwrap();
        let cred = crate::client::register_as(invitation, "SenderHost", Some(SOURCE))
            .await
            .unwrap();
        let paired_client = crate::client::PairedClient::new(&iroh_origin, &cred).unwrap();
        let host_id = live.app.state.lock().unwrap().host_id().unwrap();
        let saved_dest =
            crate::paired_hosts::SavedHost::for_test(&host_id, "Dest", &iroh_origin, paired_client);
        // Because a previous link from `SOURCE` opted out of `may_sync_memory`, the new link
        // inherits `may_sync_memory == false` until explicitly enabled!
        let check_sender_mem = || {
            let dest = saved_dest.clone();
            tokio::task::spawn_blocking(move || {
                crate::move_transport::Sender { destination: &dest }.may_sync_memory(SOURCE)
            })
        };
        assert!(!check_sender_mem().await.unwrap().unwrap());
        {
            let mut state = live.app.state.lock().unwrap();
            let dev_ids: Vec<String> = state
                .reply(None)
                .worker_hosts
                .into_iter()
                .filter(|d| d.worker.as_ref().is_some_and(|w| w.source == SOURCE))
                .map(|d| d.id)
                .collect();
            assert!(!dev_ids.is_empty());
            for dev_id in dev_ids {
                let before = state.worker_grant(&dev_id).unwrap().clone();
                state
                    .edit_worker(
                        &dev_id,
                        &before,
                        before.may_launch,
                        before.ceiling,
                        Some(true),
                        Some(true),
                    )
                    .unwrap();
            }
        }
        assert!(check_sender_mem().await.unwrap().unwrap());
        listener.stop().await;
    }

    /// Start the real key listener for `live` and make it reachable here.
    async fn key_listener(live: &live::Live) -> (String, iroh_serve::Listener) {
        let (origin, listener) = iroh_serve::start(live.app.clone()).await.unwrap();
        crate::iroh_link::know(listener.addr());
        live.app
            .state
            .lock()
            .unwrap()
            .set_iroh(Some(origin.clone()))
            .unwrap();
        (origin, listener)
    }

    /// The whole path a phone takes: the real client pairs with the host by
    /// its key, signs a settings request, opens the session socket, and loses
    /// it the moment the host revokes the device.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_pairs_and_works_over_the_host_key_until_revoked() {
        use crate::client;
        let mut live = live::start().await;
        let (origin, listener) = key_listener(&live).await;
        let state = live.app.state.clone();

        // A worker-only invitation does not pair a phone.
        let worker_only = state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants {
                worker: true,
                ..crate::admin::Grants::NONE
            })
            .unwrap();
        let wrong = client::Invitation::parse(&worker_only.url, "").unwrap();
        let refused = client::register_phone(wrong, "Phone", &ClientIdentity::default())
            .await
            .err()
            .unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);

        let invite = state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants::DEVICE)
            .unwrap();
        assert!(
            invite.sharing_url().starts_with(&format!(
                "{}/#pair=",
                crate::pairing::branded_origin(&origin)
            )),
            "{}",
            invite.sharing_url()
        );
        assert!(client::Invitation::is_qr_payload(invite.sharing_url()));
        let invitation = client::Invitation::parse(invite.sharing_url(), "").unwrap();
        let device_identity = ClientIdentity::new(Some("iOS"), Some("1.2.3"));
        let credential = client::register_phone(invitation, "Phone", &device_identity)
            .await
            .unwrap();
        let registered = state.lock().unwrap().reply(None);
        let phone = registered
            .devices
            .iter()
            .find(|d| d.id != live.id && d.label == "Phone")
            .unwrap();
        assert_eq!(phone.client, device_identity);
        // The host recorded the key the phone connected with, to vouch for it.
        let local = crate::iroh_link::local_id().await.to_string();
        assert_eq!(state.lock().unwrap().relay_endpoint_ids(), [local]);
        let paired_at = phone.paired_at.unwrap();
        assert_eq!(credential.origin(), origin);
        assert_eq!(
            credential.invitation_grants(),
            Some(crate::admin::Grants::DEVICE)
        );
        let paired = client::PairedClient::new(&origin, &credential)
            .unwrap()
            .with_identity(ClientIdentity::new(Some("iOS"), Some("1.2.4")));

        let devices = paired
            .settings(serde_json::json!({"action": "devices"}))
            .await
            .unwrap();
        let id = devices["self"].as_str().unwrap().to_owned();
        assert_ne!(id, live.id, "a new device, not the harness's");
        let row = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["platform"], "iOS");
        assert_eq!(row["app_version"], "1.2.4");
        assert_eq!(row["paired_at"], paired_at);
        assert_eq!(
            paired
                .settings(json!({"action":"rename_device", "id":id, "label":"  Pocket  "}))
                .await
                .unwrap()["status"],
            "applied"
        );
        let reply = state.lock().unwrap().reply(None);
        assert!(
            reply
                .devices
                .iter()
                .any(|d| d.id == id && d.label == "Pocket")
        );
        assert_eq!(devices["origin"], origin.as_str());
        assert_eq!(
            credential.host_name(),
            devices["host_name"].as_str(),
            "pairing and status name the host the same way"
        );
        assert!(credential.host_name().is_some_and(|n| !n.is_empty()));

        let session = paired.session().await.unwrap();
        let mut host = tokio::time::timeout(Duration::from_secs(5), live.host_connected.recv())
            .await
            .expect("device authenticated over the host key")
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(30),
            receive_large_history(&mut host, session.try_clone().unwrap()),
        )
        .await
        .expect("timed out receiving the session history");
        session.set_nonblocking(true).unwrap();
        let mut session = UnixStream::from_std(session).unwrap();
        let mut byte = [0u8; 1];
        assert!(
            tokio::time::timeout(Duration::from_millis(300), session.read(&mut byte))
                .await
                .is_err(),
            "socket stays open while the device is paired"
        );
        state.lock().unwrap().revoke(&id).unwrap();
        let n = tokio::time::timeout(Duration::from_secs(10), session.read(&mut byte))
            .await
            .expect("revocation did not close the live socket")
            .unwrap_or(0);
        assert_eq!(n, 0);
        let denied = paired
            .settings(serde_json::json!({"action": "devices"}))
            .await
            .err()
            .unwrap();
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        listener.stop().await;
    }

    /// Exercise the same Hello and scoped Subscribe as a phone opening a catalog row.
    async fn receive_large_history(host: &mut UnixStream, session: std::os::unix::net::UnixStream) {
        use ox_desk_core::{
            host_protocol::{Client, Scope, Server, VERSION, read_frame, write_frame},
            runtime::Route,
        };

        const OUTPUT_BYTES: usize = 65 * 1024 * 1024;
        let scope = Scope {
            project: "/project".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let selected = scope.clone();
        let phone = tokio::task::spawn_blocking(move || {
            session
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut phone = std::io::BufReader::new(session);
            write_frame(phone.get_mut(), &Client::Hello { version: VERSION }).unwrap();
            assert!(matches!(
                read_frame(&mut phone).unwrap(),
                Server::Hello { .. }
            ));
            write_frame(
                phone.get_mut(),
                &Client::Subscribe {
                    scope: Some(selected),
                    after: None,
                    terminal: false,
                },
            )
            .unwrap();
            let Server::Snapshot { scopes, cursor } = read_frame(&mut phone).unwrap() else {
                panic!("expected the complete snapshot");
            };
            let text = &scopes[0].transcripts["old"].items[0].text;
            assert_eq!(text.len(), OUTPUT_BYTES);
            assert!(text.bytes().all(|b| b == b'x'));
            assert_eq!(cursor.seq, 1);
            write_frame(
                phone.get_mut(),
                &Client::ListProcesses {
                    id: "after-history".into(),
                },
            )
            .unwrap();
            assert!(
                matches!(read_frame(&mut phone).unwrap(), Server::Processes { id, .. } if id == "after-history")
            );
        });

        let mut host = BufReader::new(host);
        for request in ["hello", "subscribe", "list_processes"] {
            let mut line = Vec::new();
            host.read_until(b'\n', &mut line).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&line).unwrap()["type"],
                request
            );
            match request {
                "hello" => bridge::write(
                    host.get_mut(),
                    &Server::Hello {
                        version: VERSION,
                        capabilities: vec![],
                        projects: vec![scope.project.clone()],
                        routes: vec![scope.route.clone()],
                        host: None,
                    },
                )
                .await
                .unwrap(),
                "subscribe" => {
                    // Write the host encoder's snapshot in pieces to keep the test host
                    // from also holding a second copy of this large tool result.
                    let snapshot: Server = serde_json::from_value(json!({
                        "type":"snapshot","cursor":{"epoch":"boot","seq":1},
                        "scopes":[{"scope":scope,"connection":"ready","capabilities":[],"sessions":[],
                            "asks":[],"detail":null,"transcripts":{"old":{"detail":null,"items":[{
                                "turn":"1","id":"1","role":"tool","revision":1,"detail":null,
                                "text":"OUTPUT_PLACEHOLDER"
                            }]}}}]
                    })).unwrap();
                    let sample = serde_json::to_string(&snapshot).unwrap();
                    let (before, after) = sample.split_once("OUTPUT_PLACEHOLDER").unwrap();
                    let writer = host.get_mut();
                    writer.write_all(before.as_bytes()).await.unwrap();
                    let block = vec![b'x'; 64 * 1024];
                    for _ in 0..(OUTPUT_BYTES / block.len()) {
                        writer.write_all(&block).await.unwrap();
                    }
                    writer.write_all(after.as_bytes()).await.unwrap();
                    writer.write_all(b"\n").await.unwrap();
                }
                _ => bridge::write(
                    host.get_mut(),
                    &Server::Processes {
                        id: "after-history".into(),
                        processes: vec![],
                    },
                )
                .await
                .unwrap(),
            }
        }
        phone.await.unwrap();
    }

    /// Another host links to this one by its key, the way a worker link and a
    /// session move reach it: enrolled as a host, with signed worker requests.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_host_links_over_the_host_key() {
        use crate::client;
        const SOURCE: &str = "11111111-1111-4111-8111-111111111111";
        const TARGET: &str = "22222222-2222-4222-8222-222222222222";
        let mut live = live::start().await;
        fs::write(live.state_dir().join("host-id"), TARGET).unwrap();
        let (origin, listener) = key_listener(&live).await;
        let state = live.app.state.clone();
        let invite = state
            .lock()
            .unwrap()
            .invite(crate::access::WORKER_HOST)
            .unwrap();
        let invitation = client::Invitation::parse(&invite.url, "").unwrap();
        let credential = client::register_as(invitation, "Source host", Some(SOURCE))
            .await
            .unwrap();
        assert_eq!(
            credential.invitation_grants(),
            Some(crate::access::WORKER_HOST)
        );
        let link = client::PairedClient::new(&origin, &credential).unwrap();
        let info = link
            .worker_request(serde_json::json!({"action": "info"}))
            .await
            .unwrap();
        assert_eq!(info["id"], TARGET);
        assert!(info["grant"].is_object(), "{info}");
        // A host link is not an operator device: it has no settings access.
        assert!(
            link.settings(serde_json::json!({"action": "devices"}))
                .await
                .is_err()
        );
        // The worker role is spent; the same invitation still pairs a device.
        let again = client::Invitation::parse(&invite.url, "").unwrap();
        assert!(
            client::register_as(again, "Source host", Some(SOURCE))
                .await
                .is_err()
        );
        let cleanup = json!({"action":"maintenance", "request":{"operation":"estimate"}});
        assert_eq!(
            link.worker_request(cleanup.clone())
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let device = client::Invitation::parse(&invite.url, "").unwrap();
        let desktop = client::register(device, "Desktop").await.unwrap();
        let desktop = client::PairedClient::new(&origin, &desktop).unwrap();
        let links = desktop
            .settings(json!({"action":"worker_links"}))
            .await
            .unwrap();
        let id = links["incoming"][0]["id"].as_str().unwrap();
        let edit = json!({
            "action":"edit_host_use", "id":id,
            "before":links["host_use"][id],
            "after":{"by_name":true,"note":"Use for iOS builds"}
        });
        assert!(link.settings(edit.clone()).await.is_err());
        let reply = desktop.settings(edit).await.unwrap();
        assert_eq!(reply["host_use"]["note"], "Use for iOS builds");
        let latest = desktop
            .settings(json!({"action":"worker_links"}))
            .await
            .unwrap();
        assert_eq!(latest["host_use"][id], reply["host_use"]);
        let inventory = link.worker_request(json!({"action":"inventory"}));
        let stand_in = async {
            use ox_desk_core::host_protocol::{Client, HostInfo, Server, VERSION};
            let mut socket = BufReader::new(live.host_connected.recv().await.unwrap());
            let mut hello = String::new();
            socket.read_line(&mut hello).await.unwrap();
            assert!(matches!(
                serde_json::from_str(&hello).unwrap(),
                Client::Hello { .. }
            ));
            bridge::write(
                socket.get_mut(),
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec!["worker_inventory".into()],
                    projects: vec![],
                    routes: vec![],
                    host: Some(HostInfo {
                        id: Some(TARGET.into()),
                        name: None,
                        version: "test".into(),
                        epoch: "test".into(),
                        labels: vec![],
                        resources: None,
                        mode_policy: None,
                        subscription_limits: Default::default(),
                        subscription_usage: None,
                    }),
                },
            )
            .await
            .unwrap();
        };
        let (inventory, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(inventory, stand_in)
        })
        .await
        .unwrap();
        let inventory = inventory.unwrap();
        assert_eq!(inventory["host_use"], reply["host_use"]);
        assert_eq!(inventory["grant"], info["grant"]);
        let paused = desktop
            .settings(json!({
                "action":"edit_host_pause", "id":id, "before":null, "length":"hour"
            }))
            .await
            .unwrap();
        assert_eq!(paused["status"], "applied");
        assert!(paused["pause"]["until"].is_i64());
        let paused_info = link.worker_request(json!({"action":"info"})).await.unwrap();
        assert_eq!(paused_info["grant"]["may_launch"], false);
        let resumed = desktop
            .settings(json!({
                "action":"edit_host_pause", "id":id, "before":paused["pause"], "length":null
            }))
            .await
            .unwrap();
        assert_eq!(resumed, json!({"status":"applied","pause":null}));
        let resumed_info = link.worker_request(json!({"action":"info"})).await.unwrap();
        assert_eq!(resumed_info["grant"], info["grant"]);

        state
            .lock()
            .unwrap()
            .edit_cleanup_access(id, false, true)
            .unwrap();
        assert_eq!(
            link.worker_request(cleanup).await.unwrap()["status"],
            "unsupported"
        );
        link.worker_request(serde_json::json!({"action": "revoke_self"}))
            .await
            .unwrap();
        assert!(
            link.worker_request(serde_json::json!({"action": "info"}))
                .await
                .is_err()
        );
        listener.stop().await;
    }

    /// An invitation without the worker grant never becomes a worker link,
    /// and asking for that role does not spend its device role.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_invitation_redeemed_as_a_worker_link_is_refused() {
        use crate::client;
        const SOURCE: &str = "33333333-3333-4333-8333-333333333333";
        let live = live::start().await;
        fs::write(
            live.state_dir().join("host-id"),
            "44444444-4444-4444-8444-444444444444",
        )
        .unwrap();
        let (origin, listener) = key_listener(&live).await;
        let state = live.app.state.clone();
        let invite = state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants {
                terminal: true,
                ..crate::admin::Grants::DEVICE
            })
            .unwrap();
        let as_worker = client::Invitation::parse(&invite.url, "").unwrap();
        let refused = client::register_as(as_worker, "Source host", Some(SOURCE))
            .await
            .err()
            .unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        assert!(state.lock().unwrap().reply(None).worker_hosts.is_empty());
        let as_device = client::Invitation::parse(&invite.url, "").unwrap();
        let credential = client::register(as_device, "Desktop").await.unwrap();
        let grants = credential.invitation_grants().unwrap();
        assert!(grants.device && grants.terminal && !grants.worker);
        let paired = client::PairedClient::new(&origin, &credential).unwrap();
        let devices = paired
            .settings(serde_json::json!({"action": "devices"}))
            .await
            .unwrap();
        let me = devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == devices["self"])
            .unwrap()
            .clone();
        assert_eq!(me["class"], "desktop");
        assert_eq!(me["terminal"], true);
        listener.stop().await;
    }

    /// A terminal's challenge is fetched while its socket is upgraded, so
    /// opening one waits for one round trip to the host before the request
    /// goes out, not two. A prepared terminal costs the same and overlaps
    /// with a listing: a screen that lists first and then opens a new shell
    /// waits for one round trip where it waited for four, and a prepared
    /// terminal it does not open costs the host no challenge.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_terminal_waits_for_one_round_trip_before_its_request() {
        use crate::{client, terminal_protocol::OpenTerminal};
        let live = live::start().await;
        let (origin, listener) = key_listener(&live).await;
        let invite = live
            .app
            .state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants {
                terminal: true,
                ..crate::admin::Grants::DEVICE
            })
            .unwrap();
        let invitation = client::Invitation::parse(&invite.url, "").unwrap();
        let credential = client::register(invitation, "Phone").await.unwrap();
        let paired = client::PairedClient::new(&origin, &credential).unwrap();
        // The connection is up; from here only requests pay the delay.
        assert!(paired.list_terminals().await.unwrap().is_empty());
        const TRIP: Duration = Duration::from_millis(700);
        crate::iroh_link::delay_streams(&origin, TRIP);

        let started = std::time::Instant::now();
        assert!(paired.list_terminals().await.unwrap().is_empty());
        let took = started.elapsed();
        assert!(took >= TRIP && took < 2 * TRIP, "{took:?}");

        let started = std::time::Instant::now();
        let (listed, prepared) = tokio::join!(
            paired.list_terminals(),
            paired.prepare_terminal(OpenTerminal::List, None),
        );
        assert!(listed.unwrap().is_empty());
        let operator = prepared.unwrap().open().await.unwrap();
        let took = started.elapsed();
        assert!(took >= TRIP && took < 2 * TRIP, "{took:?}");
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), operator.next())
                .await
                .unwrap(),
            Some(crate::terminal_protocol::Event::Sessions { .. })
        ));

        // A terminal prepared and then not opened, as when the phone shows
        // its chooser, leaves its challenge to the next terminal. The host
        // allows a device eight outstanding challenges, so without that the
        // ninth chooser would fail.
        crate::iroh_link::delay_streams(&origin, Duration::ZERO);
        for _ in 0..10 {
            drop(
                paired
                    .prepare_terminal(OpenTerminal::List, None)
                    .await
                    .unwrap(),
            );
        }
        assert!(paired.list_terminals().await.unwrap().is_empty());

        // A prepared terminal whose challenge the host may have forgotten
        // by the time it is opened signs its request with a new one.
        let mut prepared = paired
            .prepare_terminal(OpenTerminal::List, None)
            .await
            .unwrap();
        prepared.age(Duration::from_secs(50));
        live.app.state.lock().unwrap().forget_challenges();
        let operator = prepared.open().await.unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), operator.next())
                .await
                .unwrap(),
            Some(crate::terminal_protocol::Event::Sessions { .. })
        ));
        listener.stop().await;
    }

    /// The host key is public, so a key that has not paired gets a small
    /// room it cannot stay in, and a device that pairs leaves it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_that_has_not_paired_cannot_hold_the_hosts_connections() {
        use crate::iroh_link;
        let live = live::start().await;
        let limits = iroh_serve::Limits {
            unpaired: 2,
            unpaired_time: Duration::from_millis(700),
            recheck: Duration::from_millis(50),
            ..Default::default()
        };
        let (_, listener) = iroh_serve::start_with(live.app.clone(), limits)
            .await
            .unwrap();
        let addr = listener.addr();
        let connect = || async {
            let endpoint = iroh_link::builder().bind().await.unwrap();
            let connection = endpoint
                .connect(addr.clone(), iroh_link::ALPN)
                .await
                .unwrap();
            (endpoint, connection)
        };
        let closed = |connection: iroh::endpoint::Connection| async move {
            tokio::time::timeout(Duration::from_secs(3), connection.closed())
                .await
                .is_ok()
        };

        // A third arrival takes the place of the oldest.
        let (first, second, third) = (connect().await, connect().await, connect().await);
        assert!(closed(first.1.clone()).await, "the oldest gives way");
        assert!(second.1.close_reason().is_none());
        // And none of them may stay.
        assert!(closed(second.1.clone()).await && closed(third.1.clone()).await);

        // A device that shows its credential on the connection is paired:
        // it stays past the time, with everything it has open.
        let device = connect().await;
        let (mut send, mut recv) = device.1.open_bi().await.unwrap();
        let body = r#"{"purpose":"connect"}"#;
        let request = format!(
            "POST /api/challenge HTTP/1.1\r\nhost: x\r\ncookie: __Host-ox-device={}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            live.cookie,
            body.len()
        );
        send.write_all(request.as_bytes()).await.unwrap();
        let reply = recv.read_to_end(64 * 1024).await.unwrap();
        assert!(reply.starts_with(b"HTTP/1.1 200"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(device.1.close_reason().is_none());
        // An unpaired key has 8 streams from the handshake on; the ninth
        // waits. The device that paired has room for more.
        let many = |connection: iroh::endpoint::Connection, count: usize| async move {
            let mut open = Vec::new();
            for _ in 0..count {
                match tokio::time::timeout(Duration::from_millis(300), connection.open_bi()).await {
                    Ok(Ok(stream)) => open.push(stream),
                    _ => break,
                }
            }
            open.len()
        };
        let crowd = connect().await;
        assert_eq!(many(crowd.1.clone(), 12).await, 8);
        assert_eq!(many(device.1.clone(), 12).await, 12);
        // A device whose key the host knows is not among the unpaired at all.
        let stranger = connect().await;
        let again = device
            .0
            .connect(addr.clone(), iroh_link::ALPN)
            .await
            .unwrap();
        let (_a, _b) = (connect().await, connect().await);
        assert!(closed(stranger.1.clone()).await);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(again.close_reason().is_none());
        listener.stop().await;
        // Stopping closes every connection.
        assert!(closed(again).await && closed(device.1.clone()).await);
    }

    /// A session socket is opened while its proof is fetched, and the host
    /// waits 5 seconds for a socket's first message. A proof that took
    /// longer still opens a session: it goes on a socket opened for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_proof_that_came_late_still_opens_a_session() {
        use futures_util::StreamExt as _;
        let live = live::start().await;
        let (origin, listener) = key_listener(&live).await;
        let invite = live
            .app
            .state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants::DEVICE)
            .unwrap();
        let invitation = crate::client::Invitation::parse(&invite.url, "").unwrap();
        let credential = crate::client::register(invitation, "Desktop")
            .await
            .unwrap();
        let paired = crate::client::PairedClient::new(&origin, &credential).unwrap();
        let mut socket = paired
            .websocket_with("socket", async {
                tokio::time::sleep(Duration::from_millis(5500)).await;
                paired.proof("connect", None).await
            })
            .await
            .unwrap();
        // The host has not closed it: nothing arrives, or a frame does.
        let next = tokio::time::timeout(Duration::from_millis(700), socket.next()).await;
        assert!(
            !matches!(
                next,
                Ok(None
                    | Some(Err(_))
                    | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))))
            ),
            "{next:?}"
        );
        listener.stop().await;
    }

    /// Nothing a peer sends on the host key names its identity, only the API
    /// is served there, and turning the key off denies every device.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_host_key_grants_nothing_to_headers_and_closes_with_the_key() {
        use crate::iroh_link;
        let live = live::start().await;
        let (origin, listener) = key_listener(&live).await;
        let state = live.app.state.clone();

        let raw = |head: String, body: &'static str| {
            let origin = origin.clone();
            async move {
                let mut stream = iroh_link::open(&origin).await.unwrap();
                let request = format!(
                    "{head}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut reply = String::new();
                let _ = stream.read_to_string(&mut reply).await;
                reply.split(' ').nth(1).unwrap_or_default().to_owned()
            }
        };
        // An identity header without a credential grants nothing.
        let forged =
            "POST /api/challenge HTTP/1.1\r\nhost: x\r\ntailscale-user-login: me@example.test\r\n"
                .to_owned();
        assert_eq!(raw(forged, r#"{"purpose":"connect"}"#).await, "403");
        // The harness device's credential works on the key, with or without
        // any header naming a login.
        let paired = format!(
            "POST /api/challenge HTTP/1.1\r\nhost: x\r\ntailscale-user-login: other@example.test\r\ncookie: __Host-ox-device={}\r\n",
            live.cookie
        );
        assert_eq!(raw(paired, r#"{"purpose":"connect"}"#).await, "200");
        // No browser client or assets are served.
        assert_eq!(raw("GET / HTTP/1.1\r\nhost: x\r\n".into(), "").await, "403");
        // A device that asks whether the host is still there gets an answer,
        // credential or not: any reply shows the connection is alive.
        assert!(iroh_link::host_answers(&origin).await);
        assert_eq!(
            raw("GET /sw.js HTTP/1.1\r\nhost: x\r\n".into(), "").await,
            "403"
        );
        // Without an open window, a request to pair through one is refused.
        let ask = r#"{"key":"k","role":"device","kind":"phone","label":"Phone"}"#;
        let window = "POST /api/pair/window HTTP/1.1\r\nhost: x\r\n".to_owned();
        assert_eq!(raw(window.clone(), ask).await, "403");
        state.lock().unwrap().open_window().unwrap();
        assert_eq!(raw(window, ask).await, "202");
        let pending = state.lock().unwrap().reply(None).pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].role, crate::admin::Role::Device);

        // Turning the key off withdraws invitations, windows and access.
        let invite = state
            .lock()
            .unwrap()
            .invite(crate::admin::Grants::DEVICE)
            .unwrap();
        let invitation = crate::client::Invitation::parse(&invite.url, "").unwrap();
        let credential =
            crate::client::register_phone(invitation, "Phone", &ClientIdentity::default())
                .await
                .unwrap();
        let paired = crate::client::PairedClient::new(&origin, &credential).unwrap();
        paired
            .settings(serde_json::json!({"action": "devices"}))
            .await
            .unwrap();
        state.lock().unwrap().set_iroh(None).unwrap();
        assert!(
            state
                .lock()
                .unwrap()
                .invite(crate::admin::Grants::DEVICE)
                .is_err()
        );
        assert!(state.lock().unwrap().reply(None).pending.is_empty());
        let off = paired
            .settings(serde_json::json!({"action": "devices"}))
            .await;
        assert_eq!(off.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        assert!(state.lock().unwrap().identity(&live.cookie).is_none());
        listener.stop().await;
    }

    /// The pairing request names a role; the older `class` field is accepted
    /// for one release, and a role with a contradicting kind is refused.
    #[tokio::test]
    async fn pair_requests_name_a_role_and_accept_the_older_class_field() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        use live::{Req, send};
        use p256::{
            ecdsa::{Signature, SigningKey, signature::Signer},
            elliptic_curve::rand_core::OsRng,
        };
        const SOURCE: &str = "55555555-5555-4555-8555-555555555555";
        let live = live::start().await;
        fs::write(
            live.state_dir().join("host-id"),
            "66666666-6666-4666-8666-666666666666",
        )
        .unwrap();
        let key = SigningKey::random(&mut OsRng);
        let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        let sign = |message: &str| -> String {
            let sig: Signature = key.sign(message.as_bytes());
            B64.encode(sig.to_bytes())
        };
        let code = || {
            live.app
                .state
                .lock()
                .unwrap()
                .invite(crate::access::WORKER_HOST)
                .unwrap()
                .url
                .split_once("#pair=")
                .unwrap()
                .1
                .to_owned()
        };
        let pair = |body: String| {
            let addr = live.addr;
            async move {
                let (status, mut stream) = send(
                    addr,
                    Req {
                        method: "POST",
                        path: "/api/pair",
                        body: &body,
                        ..Req::default()
                    },
                    true,
                )
                .await;
                let mut text = String::new();
                let _ = stream.read_to_string(&mut text).await;
                (status, text)
            }
        };

        // A role with a kind that contradicts it is malformed.
        let c = code();
        for asked in [
            json!({"role": "device", "kind": "host"}),
            json!({"role": "worker", "kind": "desktop", "source": SOURCE}),
            json!({"kind": "phone"}),
        ] {
            let mut body = asked.clone();
            body["code"] = json!(c);
            body["key"] = json!(public);
            body["signature"] = json!(sign(&c));
            body["label"] = json!("Device");
            assert_eq!(pair(body.to_string()).await.0, 400, "{asked}");
        }

        // The older `class` field: a desktop, then a host with its source,
        // each redeeming its own role of one {device, worker} invitation.
        let c = code();
        let desktop = json!({"class": "desktop", "code": c, "key": public,
            "signature": sign(&c), "label": "Desktop"});
        let (status, body) = pair(desktop.to_string()).await;
        assert_eq!(status, 200, "{body}");
        let grants: serde_json::Value =
            serde_json::from_str(body.rsplit("\r\n\r\n").next().unwrap()).unwrap();
        assert_eq!(
            grants["grants"],
            json!({"device": true, "terminal": false, "worker": true})
        );
        // An iroh:// address carries no hostname, so the reply names the host.
        assert_eq!(
            grants["host_name"],
            live.app.state.lock().unwrap().display_name()
        );
        assert!(!grants["host_name"].as_str().unwrap().is_empty());
        let host = json!({"class": "host", "source": SOURCE, "code": c, "key": public,
            "signature": sign(&format!("{c}.host.{SOURCE}")), "label": "Source host"});
        assert_eq!(pair(host.to_string()).await.0, 200);
        // Both roles are spent, so the invitation is gone.
        let again = json!({"role": "device", "kind": "phone", "code": c, "key": public,
            "signature": sign(&c), "label": "Phone"});
        assert_eq!(pair(again.to_string()).await.0, 403);
        let reply = live.app.state.lock().unwrap().reply(None);
        assert_eq!(reply.worker_hosts.len(), 1);
        assert!(reply.devices.iter().any(|d| d.label == "Desktop"
            && d.class == crate::admin::DeviceClass::Desktop
            && d.worker.is_none()));
    }

    /// A client from before compression gets one text error it shows as the
    /// reason, and the socket closes without reaching the session host.
    #[tokio::test]
    async fn a_session_socket_without_compression_is_told_to_update() {
        use live::{Req, send, start};
        let mut live = start().await;
        let cookie = live.cookie.clone();
        let upgrade = Req {
            path: "/api/socket",
            cookie: Some(&cookie),
            extra: &[
                ("connection", "Upgrade"),
                ("upgrade", "websocket"),
                ("sec-websocket-version", "13"),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ("x-ox-history-blocks", "1"),
            ],
            ..Req::default()
        };
        let (status, ws) = send(live.addr, upgrade, false).await;
        assert_eq!(status, 101);
        let mut socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            ws,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message;
        // What such a client sends: its proof, then its hello.
        socket
            .send(Message::text(live::proof(&live)))
            .await
            .unwrap();
        socket
            .send(Message::text(r#"{"type":"hello","version":6}"#))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let Message::Text(text) = frame else {
            panic!("expected a text error, got {frame:?}");
        };
        assert!(matches!(
            serde_json::from_str::<ox_desk_core::host_protocol::Server>(&text).unwrap(),
            ox_desk_core::host_protocol::Server::Error { id: None, message }
                if message == crate::bridge::UPDATE_CLIENT
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), socket.next())
                .await
                .unwrap(),
            None | Some(Ok(Message::Close(_))) | Some(Err(_))
        ));
        assert!(live.host_connected.try_recv().is_err());
    }

    #[tokio::test]
    async fn revoking_a_device_closes_its_live_socket_immediately() {
        use live::{Req, send, start, text_frame};
        let mut live = start().await;
        let cookie = live.cookie.clone();
        let upgrade = Req {
            path: "/api/socket",
            cookie: Some(&cookie),
            extra: &[
                ("connection", "Upgrade"),
                ("upgrade", "websocket"),
                ("sec-websocket-version", "13"),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ("x-ox-compression", "zstd"),
            ],
            ..Req::default()
        };
        let (status, mut ws) = send(live.addr, upgrade, false).await;
        assert_eq!(status, 101);
        ws.write_all(&text_frame(&live::proof(&live)))
            .await
            .unwrap();
        // The bridge opens its session-host connection only after the proof verifies.
        let _host = tokio::time::timeout(Duration::from_secs(5), live.host_connected.recv())
            .await
            .expect("device authenticated")
            .unwrap();
        let mut first = [0u8; 2];
        assert!(
            tokio::time::timeout(Duration::from_millis(300), ws.read(&mut first))
                .await
                .is_err(),
            "socket stays open while the device is paired"
        );
        live.app.state.lock().unwrap().revoke(&live.id).unwrap();
        // No further client traffic: the host closes the socket on its own.
        let n = tokio::time::timeout(Duration::from_secs(10), ws.read(&mut first))
            .await
            .expect("revocation did not close the live socket")
            .unwrap();
        assert!(n == 0 || first[0] & 0x0f == 0x8, "expected a close frame");
    }

    #[tokio::test]
    async fn signed_host_mode_edits_preserve_the_current_policy_on_conflict() {
        use live::{Req, send, settings_body, start};

        let live = start().await;
        for (request, expected_status, expected_policy) in [
            (
                r#"{"action":"host_mode_policy"}"#,
                200,
                Some("follow_interface"),
            ),
            (
                r#"{"action":"host_mode_policy","set":"always_read"}"#,
                200,
                Some("always_read"),
            ),
            (
                r#"{"action":"host_mode_policy","before":"always_read","set":"always_write"}"#,
                200,
                Some("always_write"),
            ),
            (
                r#"{"action":"host_mode_policy","before":"always_read","set":"always_classifier"}"#,
                409,
                None,
            ),
            (
                r#"{"action":"host_mode_policy"}"#,
                200,
                Some("always_write"),
            ),
        ] {
            let body = settings_body(&live, &live.id, request);
            let (status, mut stream) = send(
                live.addr,
                Req {
                    method: "POST",
                    path: "/api/settings",
                    cookie: Some(&live.cookie),
                    body: &body,
                    ..Req::default()
                },
                true,
            )
            .await;
            assert_eq!(status, expected_status);
            if let Some(policy) = expected_policy {
                let mut body = String::new();
                stream.read_to_string(&mut body).await.unwrap();
                let reply: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(reply, json!({"policy": policy}));
            }
        }
    }

    #[tokio::test]
    async fn a_paired_phone_reads_and_changes_the_push_service_and_its_status_follows() {
        use live::{Req, send, settings_body, start};

        const STATUS: &str = r#"{"action":"native_push_status"}"#;
        let live = start().await;
        async fn settings(live: &live::Live, request: &str) -> (u16, serde_json::Value) {
            let body = settings_body(live, &live.id, request);
            let (status, mut stream) = send(
                live.addr,
                Req {
                    method: "POST",
                    path: "/api/settings",
                    cookie: Some(&live.cookie),
                    body: &body,
                    ..Req::default()
                },
                true,
            )
            .await;
            let mut text = String::new();
            stream.read_to_string(&mut text).await.unwrap();
            (status, serde_json::from_str(&text).unwrap_or_default())
        }

        // A fresh host uses the built-in service, so the phone may enroll.
        let built_in = json!({"enabled": true, "origin": crate::push_service::DEFAULT_ORIGIN});
        assert_eq!(
            settings(&live, r#"{"action":"push_service"}"#).await,
            (200, built_in.clone())
        );
        assert_eq!(
            settings(&live, STATUS).await,
            (200, json!({"status": "disabled"}))
        );

        // Turned off from the phone: the host stops offering enrollment.
        let off = json!({"enabled": false, "origin": crate::push_service::DEFAULT_ORIGIN});
        let edit = json!({"action": "push_service", "edit": {"before": built_in, "after": off}});
        assert_eq!(settings(&live, &edit.to_string()).await, (200, off.clone()));
        assert_eq!(
            settings(&live, STATUS).await,
            (200, json!({"status": "not_configured"}))
        );

        // The same edit again is stale, and a malformed origin is refused.
        assert_eq!(settings(&live, &edit.to_string()).await.0, 409);
        let bad = json!({"action": "push_service", "edit": {
            "before": off,
            "after": {"enabled": true, "origin": "http://push.example"},
        }});
        assert_eq!(settings(&live, &bad.to_string()).await.0, 400);

        // And on again, which leaves no file behind.
        let on = json!({"action": "push_service", "edit": {"before": off, "after": built_in}});
        assert_eq!(settings(&live, &on.to_string()).await, (200, built_in));
        assert!(!live.state_dir().join("mobile-push-relay.json").exists());
        assert_eq!(
            settings(&live, STATUS).await,
            (200, json!({"status": "disabled"}))
        );
    }

    #[tokio::test]
    async fn native_push_settings_are_signed_bound_and_carry_only_a_status() {
        use live::{Req, pair_device, send, settings_body, start, write_relay_config};

        const STATUS: &str = r#"{"action":"native_push_status"}"#;
        const ENABLE: &str = r#"{"action":"native_push_enable","provider":"apns","routing_token":"routing-token-fixture"}"#;
        const DISABLE: &str = r#"{"action":"native_push_disable"}"#;
        const BUTTONS_ON: &str = r#"{"action":"native_push_fcm_action_mode","enabled":true}"#;
        const BUTTONS_OFF: &str = r#"{"action":"native_push_fcm_action_mode","enabled":false}"#;

        let live = start().await;
        fn post<'a>(cookie: &'a str, body: &'a str) -> Req<'a> {
            Req {
                method: "POST",
                path: "/api/settings",
                cookie: Some(cookie),
                body,
                ..Req::default()
            }
        }
        async fn body_of(stream: tokio::net::TcpStream) -> serde_json::Value {
            let mut stream = stream;
            let mut body = String::new();
            stream.read_to_string(&mut body).await.unwrap();
            serde_json::from_str(&body).unwrap()
        }

        // A proof that was not issued for this request grants nothing.
        let forged = json!({
            "request": STATUS,
            "proof": {"nonce": "not-a-challenge", "signature": "not-a-signature"},
        })
        .to_string();
        assert_eq!(
            send(live.addr, post(&live.cookie, &forged), true).await.0,
            403
        );

        // A desktop's valid signature is still not a phone enrollment.
        let (desktop_cookie, desktop) = pair_device(&live, crate::admin::DeviceClass::Desktop);
        let desktop_body = settings_body(&live, &desktop, STATUS);
        assert_eq!(
            send(live.addr, post(&desktop_cookie, &desktop_body), true)
                .await
                .0,
            403
        );
        let desktop_body = settings_body(&live, &desktop, BUTTONS_OFF);
        assert_eq!(
            send(live.addr, post(&desktop_cookie, &desktop_body), true)
                .await
                .0,
            403
        );

        // While push is turned off the answer is fixed and harmless.
        let off = live.state_dir().join("mobile-push-relay.json");
        fs::write(&off, r#"{"enabled":false}"#).unwrap();
        fs::set_permissions(&off, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let body = settings_body(&live, &live.id, STATUS);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        assert_eq!(body_of(stream).await, json!({"status": "not_configured"}));
        fs::remove_file(&off).unwrap();

        let body = settings_body(&live, &live.id, BUTTONS_ON);
        assert_eq!(
            send(live.addr, post(&live.cookie, &body), true).await.0,
            422
        );

        // The built-in stateless relay leaves FCM action enrollment unchanged.
        let fcm_actions = r#"{"action":"native_push_enable","provider":"fcm","routing_token":"routing-token-fixture","approval_actions":true}"#;
        let body = settings_body(&live, &live.id, fcm_actions);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        assert_eq!(body_of(stream).await, json!({"status": "not_configured"}));
        assert!(
            !live
                .state_dir()
                .join("mobile-push-enrollment.json")
                .exists()
        );

        write_relay_config(&live);
        let body = settings_body(&live, &live.id, STATUS);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        assert_eq!(body_of(stream).await, json!({"status": "disabled"}));

        let apns_actions = r#"{"action":"native_push_enable","provider":"apns","routing_token":"routing-token-fixture","approval_actions":true}"#;
        let body = settings_body(&live, &live.id, apns_actions);
        assert_eq!(
            send(live.addr, post(&live.cookie, &body), true).await.0,
            400
        );

        // Enabling records a pending registration for this caller only, and
        // the reply never carries the token or an installation id.
        let body = settings_body(&live, &live.id, ENABLE);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        let reply = body_of(stream).await;
        assert_eq!(reply, json!({"status": "pending"}));
        assert_eq!(reply.as_object().unwrap().len(), 1);

        let stored =
            fs::read_to_string(live.state_dir().join("mobile-push-enrollment.json")).unwrap();
        assert!(stored.contains("routing-token-fixture"));

        let (other_cookie, other) = pair_device(&live, crate::admin::DeviceClass::Phone);
        let body = settings_body(&live, &other, STATUS);
        let (status, stream) = send(live.addr, post(&other_cookie, &body), true).await;
        assert_eq!(status, 200);
        assert_eq!(body_of(stream).await, json!({"status": "disabled"}));
        let body = settings_body(&live, &other, BUTTONS_OFF);
        assert_eq!(
            send(live.addr, post(&other_cookie, &body), true).await.0,
            409
        );
        let body = settings_body(&live, &live.id, BUTTONS_OFF);
        assert_eq!(
            send(live.addr, post(&live.cookie, &body), true).await.0,
            409
        );

        // The action shape has no device field; an extra id is refused.
        let with_id = r#"{"action":"native_push_enable","provider":"apns","routing_token":"routing-token-fixture","id":"other"}"#;
        let body = settings_body(&live, &live.id, with_id);
        assert_eq!(
            send(live.addr, post(&live.cookie, &body), true).await.0,
            400
        );

        // Disabling takes effect locally and leaves a token-free tombstone.
        let body = settings_body(&live, &live.id, DISABLE);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        assert_eq!(body_of(stream).await, json!({"status": "disabled"}));
        let stored =
            fs::read_to_string(live.state_dir().join("mobile-push-enrollment.json")).unwrap();
        assert!(!stored.contains("routing-token-fixture"));

        // The signed status still works normally afterwards, and carries no
        // token, installation id or diagnostic text.
        let body = settings_body(&live, &live.id, STATUS);
        let (status, stream) = send(live.addr, post(&live.cookie, &body), true).await;
        assert_eq!(status, 200);
        let reply = body_of(stream).await;
        assert_eq!(reply, json!({"status": "disabled"}));
        let text = reply.to_string();
        assert!(!text.contains("routing-token"));
        assert!(!text.contains("installation"));
        assert!(!text.contains("error"));
    }

    #[tokio::test]
    async fn native_push_routing_hint_requires_the_enrolled_phones_signed_opt_in() {
        use crate::admin::DeviceClass;
        use crate::push_relay::{Provider, RoutingToken, enrollment};
        use live::{Live, Req, pair_device, send, settings_body, start, write_relay_config};

        const STATUS: &str = r#"{"action":"native_push_status"}"#;
        const HINT: &str = r#"{"action":"native_push_status","routing_hint_version":1}"#;

        async fn status(live: &Live, cookie: &str, body: &str) -> (u16, String) {
            let (status, mut stream) = send(
                live.addr,
                Req {
                    method: "POST",
                    path: "/api/settings",
                    cookie: Some(cookie),
                    body,
                    ..Req::default()
                },
                true,
            )
            .await;
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            (status, reply)
        }

        let live = start().await;
        write_relay_config(&live);
        let device = enrollment::DeviceId::new(&live.id).unwrap();
        let mut store = enrollment::Store::open(live.state_dir()).unwrap();
        store
            .enroll(
                &device,
                Provider::Apns,
                &RoutingToken::new("routing-token-fixture").unwrap(),
            )
            .unwrap();
        let pending = store.pending_registration(&device).unwrap();
        let id = pending.installation_id();
        store
            .confirm_registration(&device, id, pending.generation())
            .unwrap();

        let (code, reply) =
            status(&live, &live.cookie, &settings_body(&live, &live.id, STATUS)).await;
        assert_eq!(code, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            json!({"status": "enabled"})
        );

        let (code, reply) =
            status(&live, &live.cookie, &settings_body(&live, &live.id, HINT)).await;
        assert_eq!(code, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            json!({"status": "enabled", "routing_hint": id.routing_hint_v1()})
        );

        let (other_cookie, other) = pair_device(&live, DeviceClass::Phone);
        let (code, reply) = status(&live, &other_cookie, &settings_body(&live, &other, HINT)).await;
        assert_eq!(code, 200);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            json!({"status": "disabled"})
        );

        let list = r#"{"action":"devices"}"#;
        let (code, reply) = status(&live, &other_cookie, &settings_body(&live, &other, list)).await;
        assert_eq!(code, 200);
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        let alerting = reply["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["push_alerts"] == true)
            .map(|row| row["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(alerting, [live.id.as_str()]);
        assert!(!reply.to_string().contains("routing-token-fixture"));

        let mute = r#"{"action":"push_preferences","change":{"event":"enabled","value":false}}"#;
        let (code, _) = status(&live, &live.cookie, &settings_body(&live, &live.id, mute)).await;
        assert_eq!(code, 200);
        let (code, reply) = status(&live, &other_cookie, &settings_body(&live, &other, list)).await;
        assert_eq!(code, 200);
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert!(
            reply["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["push_alerts"].is_null())
        );

        for request in [
            r#"{"action":"native_push_status","routing_hint_version":2}"#,
            r#"{"action":"native_push_status","routing_hint_version":1,"id":"other"}"#,
        ] {
            assert_eq!(
                status(
                    &live,
                    &live.cookie,
                    &settings_body(&live, &live.id, request)
                )
                .await
                .0,
                400
            );
        }
        let revoked_request = settings_body(&live, &live.id, HINT);
        live.app.state.lock().unwrap().revoke(&live.id).unwrap();
        assert_eq!(status(&live, &live.cookie, &revoked_request).await.0, 403);
    }

    #[tokio::test]
    async fn native_fcm_session_alerts_report_support_and_store_only_a_phone_opt_in() {
        use crate::admin::DeviceClass;
        use crate::push_relay::{Provider, RoutingToken, enrollment};
        use live::{Live, Req, pair_device, send, settings_body, start};

        const READ: &str = r#"{"action":"native_fcm_session_alerts"}"#;
        const ENABLE: &str = r#"{"action":"native_fcm_session_alerts","enabled":true}"#;
        const DISABLE: &str = r#"{"action":"native_fcm_session_alerts","enabled":false}"#;
        const LEGACY_ON: &str =
            r#"{"action":"push_preferences","change":{"event":"fcm_session_alerts","value":true}}"#;
        const LEGACY_READ: &str = r#"{"action":"push_preferences"}"#;

        async fn call(live: &Live, cookie: &str, body: &str) -> (u16, serde_json::Value) {
            let (status, mut stream) = send(
                live.addr,
                Req {
                    method: "POST",
                    path: "/api/settings",
                    cookie: Some(cookie),
                    body,
                    ..Req::default()
                },
                true,
            )
            .await;
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            let value = serde_json::from_str(&reply)
                .unwrap_or_else(|_| panic!("settings reply {status}: {reply:?}"));
            (status, value)
        }
        async fn status(live: &Live, cookie: &str, body: &str) -> u16 {
            send(
                live.addr,
                Req {
                    method: "POST",
                    path: "/api/settings",
                    cookie: Some(cookie),
                    body,
                    ..Req::default()
                },
                true,
            )
            .await
            .0
        }

        let live = start().await;
        // The default built-in service is stateless, and this phone has no
        // confirmed enrollment, so support is false without any relay probe.
        assert_eq!(
            call(&live, &live.cookie, &settings_body(&live, &live.id, READ)).await,
            (200, json!({"support": false, "enabled": false}))
        );
        // An explicit disable is stored independently of relay health.
        assert_eq!(
            call(
                &live,
                &live.cookie,
                &settings_body(&live, &live.id, DISABLE)
            )
            .await,
            (200, json!({"support": false, "enabled": false}))
        );
        // Enabling is refused while unsupported and stores nothing.
        assert_eq!(
            call(&live, &live.cookie, &settings_body(&live, &live.id, ENABLE)).await,
            (200, json!({"support": false, "enabled": false}))
        );

        // The legacy signed preference keeps its wire shape and storage, so
        // an older caller is unchanged.
        let (code, reply) = call(
            &live,
            &live.cookie,
            &settings_body(&live, &live.id, LEGACY_ON),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(reply["preferences"]["fcm_session_alerts"], true);
        // The dedicated read reports the stored value but not support.
        assert_eq!(
            call(&live, &live.cookie, &settings_body(&live, &live.id, READ)).await,
            (200, json!({"support": false, "enabled": true}))
        );
        // A disable clears the stored opt-in even while unsupported.
        assert_eq!(
            call(
                &live,
                &live.cookie,
                &settings_body(&live, &live.id, DISABLE)
            )
            .await,
            (200, json!({"support": false, "enabled": false}))
        );
        let (code, reply) = call(
            &live,
            &live.cookie,
            &settings_body(&live, &live.id, LEGACY_READ),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(reply["preferences"]["fcm_session_alerts"], false);

        // A confirmed FCM enrollment on the stateless built-in worker still
        // has no typed capability, and the control stays hidden.
        let device = enrollment::DeviceId::new(&live.id).unwrap();
        let mut store = enrollment::Store::open(live.state_dir()).unwrap();
        store
            .enroll(
                &device,
                Provider::Fcm,
                &RoutingToken::new("routing-token-fixture").unwrap(),
            )
            .unwrap();
        let pending = store.pending_registration(&device).unwrap();
        let installation = pending.installation_id();
        store
            .confirm_registration(&device, installation, pending.generation())
            .unwrap();
        assert_eq!(
            call(&live, &live.cookie, &settings_body(&live, &live.id, READ)).await,
            (200, json!({"support": false, "enabled": false}))
        );

        // Only a live paired phone may ask, and the action has no device
        // field of its own.
        let (desktop_cookie, desktop) = pair_device(&live, DeviceClass::Desktop);
        assert_eq!(
            status(
                &live,
                &desktop_cookie,
                &settings_body(&live, &desktop, READ)
            )
            .await,
            403
        );
        assert_eq!(
            status(
                &live,
                &live.cookie,
                &settings_body(
                    &live,
                    &live.id,
                    r#"{"action":"native_fcm_session_alerts","id":"other"}"#
                )
            )
            .await,
            400
        );
        let revoked = settings_body(&live, &live.id, READ);
        live.app.state.lock().unwrap().revoke(&live.id).unwrap();
        assert_eq!(status(&live, &live.cookie, &revoked).await, 403);
    }
}
