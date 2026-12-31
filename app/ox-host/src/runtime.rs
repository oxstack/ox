use ox_desk_core::{
    claude::catalog::Profiles,
    host_protocol::Scope,
    links::{LinkEvent, codex},
    ports::ox,
    runtime::{Billing, Route, Runtime},
    settings_protocol::{ClaudeProfiles, ModelEfforts, Request},
    store::{
        Profile, Store,
        claude::{API_PROVIDER, Launcher, SUBSCRIPTION_PROVIDER},
    },
};
use ox_host_service::{RouteInputs, route_inputs};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const PREPARED_TTL: Duration = Duration::from_secs(5);

pub(crate) struct Prepared {
    alias: Vec<String>,
    alias_efforts: std::collections::HashMap<String, ModelEfforts>,
    pub(crate) provider_endpoints: ox_desk_core::planner::ProviderEndpointClassifier,
    provider: Option<String>,
    pub routes: Vec<Route>,
    pub yolo_grant_projects: Vec<PathBuf>,
    inputs: Option<RouteInputs>,
    when: Instant,
}
impl Prepared {
    pub(crate) fn has_api_provider(&self) -> bool {
        self.provider.is_some()
    }
    fn current(&self) -> bool {
        self.when.elapsed() < PREPARED_TTL && self.inputs.is_some() && self.inputs == route_inputs()
    }
}
#[derive(Clone)]
struct CachedSnapshot {
    models: Vec<String>,
    alias_efforts: HashMap<String, ModelEfforts>,
    provider_endpoints: ox_desk_core::planner::ProviderEndpointClassifier,
    api_provider: Option<String>,
    chatgpt_account: bool,
    claude_account: bool,
    yolo_grant_projects: Vec<PathBuf>,
}
type OxMeta = (u64, u64, u64, i64, i64);
type SnapshotKey = (PathBuf, OsString);
type SnapshotCache = HashMap<SnapshotKey, (OxMeta, RouteInputs, Instant, CachedSnapshot)>;
type SnapshotFlights = HashMap<SnapshotKey, Weak<Mutex<()>>>;
static SNAPSHOT_CACHE: OnceLock<Mutex<SnapshotCache>> = OnceLock::new();
static SNAPSHOT_FLIGHTS: OnceLock<Mutex<SnapshotFlights>> = OnceLock::new();

fn snapshot_flight(key: &SnapshotKey) -> Arc<Mutex<()>> {
    let flights = SNAPSHOT_FLIGHTS.get_or_init(Default::default);
    let mut guard = flights.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flight) = guard.get(key).and_then(Weak::upgrade) {
        return flight;
    }
    guard.retain(|_, w| w.strong_count() > 0);
    let flight = Arc::new(Mutex::new(()));
    guard.insert(key.clone(), Arc::downgrade(&flight));
    flight
}

fn ox_meta(ox: &std::path::Path) -> Option<OxMeta> {
    let m = std::fs::metadata(ox).ok()?;
    Some((m.dev(), m.ino(), m.size(), m.mtime(), m.mtime_nsec()))
}
#[derive(Default)]
struct CatalogCache {
    key: Option<(PathBuf, Option<RouteInputs>)>,
    at: Option<std::time::Instant>,
    models: Vec<String>,
    efforts: Vec<(String, ModelEfforts)>,
    loading: bool,
}
static CATALOG: std::sync::Mutex<CatalogCache> = std::sync::Mutex::new(CatalogCache {
    key: None,
    at: None,
    models: Vec::new(),
    efforts: Vec::new(),
    loading: false,
});
#[derive(Clone)]
pub(crate) struct RuntimeConfig {
    pub ox: PathBuf,
    pub path: OsString,
    /// The Desktop state directory: shared preferences, workspace and titles.
    pub(crate) desktop: PathBuf,
    /// The operator's home directory, for `~` in paths a client sends.
    pub(crate) home: Option<PathBuf>,
    /// Where Codex keeps its configuration, including OX's `codeox.toml`.
    pub(crate) codex_home: Option<PathBuf>,
    /// The operator's launch options for stock clients (`stock_options::file`).
    pub(crate) stock_clients: Option<PathBuf>,
}
impl RuntimeConfig {
    pub(crate) fn discover() -> io::Result<Self> {
        let mut paths: Vec<_> = env::var_os("PATH")
            .as_deref()
            .map(env::split_paths)
            .into_iter()
            .flatten()
            .filter(|p| p.is_absolute())
            .collect();
        let home = env::var_os("HOME").map(PathBuf::from);
        if let Some(home) = &home {
            paths.extend(
                [
                    ".local/bin",
                    ".cargo/bin",
                    ".local/share/mise/shims",
                    ".local/share/mise/command-wrappers/bin",
                    ".npm-global/bin",
                    ".volta/bin",
                ]
                .map(|p| home.join(p)),
            );
        }
        paths
            .extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
        let sibling = env::current_exe()?.with_file_name("ox");
        let ox = std::iter::once(sibling)
            .chain(paths.iter().map(|p| p.join("ox")))
            .find(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "Install the matching OX helper next to ox-host",
                )
            })?;
        let base = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                home.as_ref().map(|p| {
                    p.join(if cfg!(target_os = "macos") {
                        "Library/Application Support"
                    } else {
                        ".local/state"
                    })
                })
            })
            .ok_or_else(|| io::Error::other("No OX state directory"))?;
        let codex_home = env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        Ok(Self {
            ox,
            path: env::join_paths(paths).map_err(io::Error::other)?,
            desktop: base.join("ox/desktop"),
            home,
            codex_home,
            stock_clients: ox_desk_core::stock_options::file(),
        })
    }
    /// Load user-configured `[acp.<name>]` profiles strictly from the operator's
    /// trusted user-level config (`codex_home` and the operator's `~/.config/ox`
    /// directory). Cloned repository `codeox.toml` files are never read here.
    pub(crate) fn acp_profiles(
        &self,
    ) -> Result<std::collections::BTreeMap<String, ox_desk_core::links::acp::AcpProfile>, String>
    {
        let user_ox_config = self
            .stock_clients
            .as_deref()
            .and_then(std::path::Path::parent);
        crate::acp_profiles::load_trusted_user_profiles(self.codex_home.as_deref(), user_ox_config)
    }
    pub(crate) fn projects(&self) -> Vec<PathBuf> {
        let Ok(f) = std::fs::File::open(self.desktop.join("workspace.json")) else {
            return vec![];
        };
        let Ok(v) = serde_json::from_reader::<_, serde_json::Value>(io::BufReader::new(f)) else {
            return vec![];
        };
        std::iter::once(&v)
            .chain(v["recent"].as_array().into_iter().flatten())
            .filter_map(|r| r["project"].as_str())
            .map(PathBuf::from)
            .filter_map(|p| p.canonicalize().ok())
            .filter(|p| p.is_dir())
            .collect()
    }
    /// Disposable cache directory for derived indexes (such as `transcript-index-v1.json`).
    /// Uses `self.home` when set (never ambient `HOME` / XDG vars), falling back to
    /// `state_dir/cache` in isolated test configs so host tests never touch the developer's home.
    pub(crate) fn cache_dir(&self, state_dir: &std::path::Path) -> PathBuf {
        match &self.home {
            Some(home) => {
                if cfg!(target_os = "macos") {
                    home.join("Library/Caches/ox/host")
                } else {
                    home.join(".cache/ox/host")
                }
            }
            None => state_dir.join("cache"),
        }
    }
    /// `ox codex … app-server` on stdio, as a session of `route` starts it.
    fn codex_app_server(
        &self,
        route: &Route,
        provider: &str,
        project: &std::path::Path,
    ) -> io::Result<std::process::Command> {
        let mut args = ox_desk_core::codex::launch_args(route, provider);
        let options =
            ox_desk_core::stock_options::Options::load(self.stock_clients.as_deref(), "codex")?;
        // OX consumes the runtime and route first. Keep the app-server subcommand last.
        args.extend_from_slice(&options.args);
        args.extend(["--no-daemon", "app-server", "--listen", "stdio://"].map(String::from));
        let mut command = std::process::Command::new(&self.ox);
        options.forward_environment(&mut command)?;
        command
            .args(args)
            .current_dir(project)
            .env("PATH", &self.path)
            .env("OX_HOST_WORKER_ROUTE", serde_json::to_string(route)?)
            .env(
                "OX_MEMORY_MAX_SENSITIVITY",
                ox_desk_core::memory::route_sensitivity_ceiling(route).as_str(),
            )
            .env_remove("OX_HOST_WORKER_PARENT");
        Ok(command)
    }
    /// `agy` for the usage read, twice: for its sign-in check and for its
    /// `/usage` command. Each has the environment a session gets: the same scrub
    /// as `store::antigravity`'s session launch, including every credential name
    /// OX manages. `None` when `agy` is not installed; an error when those names
    /// cannot be read, so the read never runs without them.
    fn antigravity_usage_command(
        &self,
        directory: &std::path::Path,
    ) -> Option<io::Result<[std::process::Command; 2]>> {
        use ox_desk_core::links::antigravity;
        antigravity::executable(&self.path)?;
        Some(
            ox::managed_credential_env_keys(&self.ox, &self.path)
                .map_err(io::Error::other)
                .and_then(|keys| {
                    let command = || {
                        antigravity::usage_command(
                            &self.path,
                            directory,
                            &keys,
                            self.stock_clients.as_deref(),
                        )
                    };
                    Ok([command()?, command()?])
                }),
        )
    }
    /// Read each signed-in subscription's limits through its stock client, launched
    /// the way a session launches it so it uses the same sign-in. Codex is asked only
    /// when OX knows its ChatGPT sign-in; Claude Code has no read outside a session.
    pub(crate) fn read_subscription_usage(&self) -> Vec<ox_desk_core::usage::probe::Outcome> {
        use ox_desk_core::usage::probe;
        const TIMEOUT: Duration = Duration::from_secs(25);
        let directory = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_dir())
            .unwrap_or_else(|| PathBuf::from("/"));
        let signed_in = || {
            self.prepare()
                .is_ok_and(|p| p.routes.contains(&Route::CODEX_SUBSCRIPTION))
        };
        let codex = self.installed(Runtime::Codex).then(|| {
            let command = signed_in()
                .then(|| self.codex_app_server(&Route::CODEX_SUBSCRIPTION, "openai", &directory));
            std::thread::spawn(move || match command {
                Some(Ok(command)) => probe::codex(command, TIMEOUT),
                Some(Err(e)) => probe::Outcome::Codex(Err(format!("Codex could not start: {e}"))),
                None => probe::Outcome::Codex(Err(
                    "Codex is not signed in with ChatGPT. Run `ox login chatgpt`.".into(),
                )),
            })
        });
        let agy = self.antigravity_usage_command(&directory).map(|command| {
            std::thread::spawn(move || match command {
                Ok([check, read]) => probe::antigravity(check, read, TIMEOUT),
                Err(e) => {
                    probe::Outcome::Antigravity(Err(format!("Antigravity could not start: {e}")))
                }
            })
        });
        [codex, agy]
            .into_iter()
            .flatten()
            .filter_map(|read| read.join().ok())
            .collect()
    }
    pub(crate) fn installed_runtimes(&self) -> Vec<Runtime> {
        Runtime::ALL
            .into_iter()
            .filter(|r| self.installed(*r))
            .collect()
    }
    pub(crate) fn installed(&self, runtime: Runtime) -> bool {
        if runtime == Runtime::Oxa {
            return self
                .ox
                .canonicalize()
                .unwrap_or_else(|_| self.ox.clone())
                .with_file_name(runtime.executable())
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        }
        env::split_paths(&self.path).any(|p| {
            p.join(runtime.executable())
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }
    pub(crate) fn prepare(&self) -> io::Result<Prepared> {
        self.prepare_with_inputs(route_inputs, route_inputs)
    }
    /// `[workers] yolo_grant_projects` from `codeox.toml`. Because those grants
    /// depend only on `codeox.toml` (tracked by `route_inputs()`), a cached
    /// snapshot with matching helper metadata and route inputs remains valid
    /// past `PREPARED_TTL`, avoiding `ox` spawns, catalog refreshes, and PATH
    /// scans on project listing and editing.
    pub(crate) fn yolo_grant_projects(&self) -> io::Result<Vec<PathBuf>> {
        self.yolo_grant_projects_with_inputs(route_inputs, route_inputs)
    }
    fn yolo_grant_projects_with_inputs(
        &self,
        read_before: impl FnOnce() -> Option<RouteInputs>,
        read_after: impl FnOnce() -> Option<RouteInputs>,
    ) -> io::Result<Vec<PathBuf>> {
        let (snap, _) = self.cached_snapshot_with_inputs(true, read_before, read_after)?;
        Ok(snap.yolo_grant_projects)
    }
    fn cached_snapshot_with_inputs(
        &self,
        allow_stale_if_inputs_match: bool,
        read_before: impl FnOnce() -> Option<RouteInputs>,
        read_after: impl FnOnce() -> Option<RouteInputs>,
    ) -> io::Result<(CachedSnapshot, Option<RouteInputs>)> {
        let before = read_before();
        let meta = ox_meta(&self.ox);
        if let (Some(inputs), Some(meta)) = (before, meta) {
            let cache = SNAPSHOT_CACHE.get_or_init(Default::default);
            let key = (self.ox.clone(), self.path.clone());
            let lookup = |guard: &SnapshotCache| {
                guard
                    .get(&key)
                    .filter(|(m, cached_inputs, at, _)| {
                        *m == meta
                            && *cached_inputs == inputs
                            && (allow_stale_if_inputs_match || at.elapsed() < PREPARED_TTL)
                    })
                    .map(|(_, _, _, snap)| snap.clone())
            };
            if let Some(snap) = lookup(&cache.lock().unwrap_or_else(|e| e.into_inner())) {
                return Ok((snap, Some(inputs)));
            }
            // Coalesce concurrent cold or expired refreshes for the same helper
            // binary so bursts spawn one `ox` settings subprocess instead of N.
            let flight = snapshot_flight(&key);
            let _flight_guard = flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap) = lookup(&cache.lock().unwrap_or_else(|e| e.into_inner())) {
                return Ok((snap, Some(inputs)));
            }
            let fresh = ox::snapshot(&self.ox, &self.path).map_err(io::Error::other)?;
            let after = read_after();
            let alias_efforts = ox::model_efforts_from_snapshot(&fresh);
            let provider_endpoints = ox::provider_endpoints_from_snapshot(&fresh);
            let snap = CachedSnapshot {
                models: fresh.models,
                alias_efforts,
                provider_endpoints,
                api_provider: fresh.api_provider,
                chatgpt_account: fresh.chatgpt_account.is_some(),
                claude_account: fresh.claude_account,
                yolo_grant_projects: fresh.yolo_grant_projects,
            };
            let stable = if before == after { after } else { None };
            if let Some(stable_inputs) = stable {
                cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, (meta, stable_inputs, Instant::now(), snap.clone()));
            }
            Ok((snap, stable))
        } else {
            let fresh = ox::snapshot(&self.ox, &self.path).map_err(io::Error::other)?;
            let after = read_after();
            let alias_efforts = ox::model_efforts_from_snapshot(&fresh);
            let provider_endpoints = ox::provider_endpoints_from_snapshot(&fresh);
            let snap = CachedSnapshot {
                models: fresh.models,
                alias_efforts,
                provider_endpoints,
                api_provider: fresh.api_provider,
                chatgpt_account: fresh.chatgpt_account.is_some(),
                claude_account: fresh.claude_account,
                yolo_grant_projects: fresh.yolo_grant_projects,
            };
            Ok((snap, if before == after { after } else { None }))
        }
    }
    fn prepare_with_inputs(
        &self,
        read_before: impl FnOnce() -> Option<RouteInputs>,
        read_after: impl FnOnce() -> Option<RouteInputs>,
    ) -> io::Result<Prepared> {
        let (s, inputs) = self.cached_snapshot_with_inputs(false, read_before, read_after)?;
        // Stars only order: the snapshot's static and starred aliases first, then every other
        // catalog alias. Discovery asks the providers, so it runs off the caller's thread and
        // the list fills in once it lands.
        let (models, discovered_efforts) = self.catalog(&s.models, inputs);
        let mut alias_efforts = s.alias_efforts;
        for (alias, efforts) in discovered_efforts {
            alias_efforts.entry(alias).or_insert(efforts);
        }
        let antigravity = ox_desk_core::links::antigravity::executable(&self.path).is_some();
        let opencode = self.installed(Runtime::OpenCode);
        let acp_routes: Vec<Route> = self
            .acp_profiles()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, profile)| {
                ox_desk_core::links::acp::resolve_executable(&profile.command, &self.path).is_some()
            })
            .map(|(name, _)| Route::acp_profile(name))
            .collect();
        let routes = Runtime::routes(&models)
            .filter(|r| {
                r.is_api()
                    || match r.runtime {
                        Runtime::Codex => s.chatgpt_account,
                        Runtime::Claude => s.claude_account,
                        Runtime::OpenCode | Runtime::Oxa => false,
                        Runtime::Antigravity => antigravity,
                    }
            })
            // OpenCode runs on OX API models only, and only where it is installed.
            .chain(
                opencode
                    .then(|| {
                        models
                            .iter()
                            .map(|alias| Runtime::OpenCode.route(Some(alias.clone())))
                    })
                    .into_iter()
                    .flatten(),
            )
            .chain(
                (s.api_provider.as_deref() == Some("codeox") && self.installed(Runtime::Oxa))
                    .then_some(models.iter())
                    .into_iter()
                    .flatten()
                    .map(|alias| Runtime::Oxa.route(Some(alias.clone()))),
            )
            .chain(acp_routes)
            .collect();
        Ok(Prepared {
            alias: models,
            alias_efforts,
            provider_endpoints: s.provider_endpoints,
            provider: s.api_provider,
            routes,
            yolo_grant_projects: s.yolo_grant_projects,
            inputs,
            when: Instant::now(),
        })
    }
    /// `base` followed by the cached discovered catalog; stale or missing entries start a
    /// background refresh (one at a time) and never block the caller.
    fn catalog(
        &self,
        base: &[String],
        inputs: Option<RouteInputs>,
    ) -> (Vec<String>, Vec<(String, ModelEfforts)>) {
        const FRESH: std::time::Duration = std::time::Duration::from_secs(120);
        let mut cache = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
        let key = (self.ox.clone(), inputs);
        let usable = cache.key.as_ref() == Some(&key);
        let fresh = usable && cache.at.is_some_and(|at| at.elapsed() < FRESH);
        if !fresh && !cache.loading && inputs.is_some() {
            cache.loading = true;
            let (ox, path) = (self.ox.clone(), self.path.clone());
            let key = key.clone();
            std::thread::spawn(move || {
                let found: Vec<String> =
                    ox::request(&ox, &path, Request::Models).unwrap_or_default();
                let found_efforts: std::collections::BTreeMap<String, ModelEfforts> =
                    ox::request(&ox, &path, Request::ModelEfforts).unwrap_or_default();
                let mut cache = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
                *cache = CatalogCache {
                    key: Some(key),
                    at: Some(std::time::Instant::now()),
                    models: found,
                    efforts: found_efforts.into_iter().collect(),
                    loading: false,
                };
            });
        }
        (
            ox_desk_core::ports::ox::merge_catalog(
                base,
                if usable { cache.models.clone() } else { vec![] },
            ),
            if usable {
                cache.efforts.clone()
            } else {
                vec![]
            },
        )
    }
    pub(crate) fn open(
        &self,
        scope: &Scope,
        prepared: Option<Prepared>,
        receive: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Store> {
        if scope.route.is_api() && !scope.route.runtime.supports_api() {
            return Err(io::Error::other(
                "Antigravity uses its native Google account.",
            ));
        }
        let settings = if scope.route.is_api() || scope.route.runtime == Runtime::Claude {
            Some(match prepared.filter(|s| s.current()) {
                Some(s) => s,
                None => self.prepare()?,
            })
        } else {
            None
        };
        // Any catalog model may open, starred or not: stars only order the lists.
        // `ox --model` validates the alias against the configured providers at
        // launch and names the closest match, so only a missing provider stops here.
        if scope.route.is_api() && settings.as_ref().is_none_or(|s| s.provider.is_none()) {
            return Err(io::Error::other(
                "Configure an OX API provider in Settings first.",
            ));
        }
        let receive = Arc::new(receive);
        let deliver = receive.clone();
        let project = scope.project.clone();
        let route = scope.route.clone();
        let mut store = match route.runtime {
            Runtime::Codex => {
                let provider = match &route.billing {
                    Billing::Subscription => "openai".to_owned(),
                    Billing::Api(_) => settings.and_then(|s| s.provider).ok_or_else(|| {
                        io::Error::other("Configure an OX API provider in Settings first.")
                    })?,
                };
                let sub = route == Route::CODEX_SUBSCRIPTION;
                let saw = AtomicBool::new(false);
                let config = self.clone();
                let command = self.codex_app_server(&route, &provider, &project)?;
                let link = codex::Link::from_command(command, move |e| {
                    match &e {
                        LinkEvent::Frame(_) => saw.store(true, Ordering::Release),
                        LinkEvent::Closed { .. }
                            if sub
                                && !saw.load(Ordering::Acquire)
                                && ox::snapshot(&config.ox, &config.path)
                                    .is_ok_and(|s| s.chatgpt_account.is_none()) =>
                        {
                            deliver(LinkEvent::SignInRequired)
                        }
                        _ => (),
                    }
                    deliver(e);
                })?;
                Store::open(
                    Profile {
                        project,
                        route,
                        provider,
                    },
                    link,
                )
            }
            Runtime::Claude => {
                let paths: ClaudeProfiles =
                    ox::request(&self.ox, &self.path, Request::ClaudeProfiles)
                        .map_err(io::Error::other)?;
                let prepared = settings.expect("Claude preflight");
                let aliases = prepared.alias;
                let alias_efforts = prepared.alias_efforts;
                let provider = if route.is_api() {
                    API_PROVIDER
                } else {
                    SUBSCRIPTION_PROVIDER
                }
                .into();
                Store::open_claude(
                    Profile {
                        project,
                        route,
                        provider,
                    },
                    Launcher {
                        ox: self.ox.clone(),
                        path: self.path.clone(),
                        profiles: Profiles {
                            subscription: paths.subscription,
                            api: paths.api,
                        },
                        index: self.desktop.join("claude-routes.json"),
                        aliases,
                        alias_efforts,
                        stock_clients: self.stock_clients.clone(),
                    },
                    move |e| deliver(e),
                )
            }
            Runtime::Oxa => return Err(io::Error::other("Oxa requires the bundled host worker")),
            Runtime::OpenCode => {
                return Err(io::Error::other(
                    "Hosted OpenCode requires an explicitly enrolled local route",
                ));
            }
            Runtime::Antigravity => {
                if let Some(acp_name) = route.acp_profile_name().map(str::to_owned) {
                    let profiles = self.acp_profiles().map_err(io::Error::other)?;
                    let acp_profile = profiles.get(&acp_name).cloned().ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "ACP profile {acp_name:?} is not configured in the operator's trusted user codeox.toml."
                            ),
                        )
                    })?;
                    if ox_desk_core::links::acp::resolve_executable(
                        &acp_profile.command,
                        &self.path,
                    )
                    .is_none()
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!(
                                "Install {:?} for ACP profile {acp_name:?} on this host, then check the connection.",
                                acp_profile.command
                            ),
                        ));
                    }
                    let index_name =
                        ox_desk_core::store::antigravity::acp_session_index_file_name(&acp_name)?;
                    let provider = format!("acp:{acp_name}");
                    Store::open_acp_profile(
                        Profile {
                            project,
                            route,
                            provider,
                        },
                        acp_name,
                        acp_profile,
                        self.path.clone(),
                        self.ox.clone(),
                        self.desktop.join(index_name),
                        move |e| deliver(e),
                    )
                } else {
                    use ox_desk_core::{links::antigravity, store::antigravity::PROVIDER};
                    if antigravity::executable(&self.path).is_none() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "Install the official Antigravity CLI on this host, then check the connection.",
                        ));
                    }
                    Store::open_antigravity(
                        Profile {
                            project,
                            route,
                            provider: PROVIDER.into(),
                        },
                        self.path.clone(),
                        self.ox.clone(),
                        self.desktop.join("antigravity-sessions.json"),
                        self.stock_clients.clone(),
                        move |e| deliver(e),
                    )
                }
            }
        }?;
        store.use_preferences_in(self.desktop.clone());
        // Kept beside the other Desktop state, so a configuration with a temporary
        // state directory never reads or changes a person's saved start models.
        store.set_start_models_file(Some(self.desktop.join(ox_desk_core::start_models::FILE)));
        if scope.route.runtime == Runtime::Antigravity {
            store.load_titles(&self.desktop.join("titles"));
            return Ok(store);
        }
        store.enable_naming(
            ox_desk_core::titles::Launcher {
                ox: self.ox.clone(),
                path: self.path.clone(),
                directory: self.desktop.join("titles"),
            },
            move |e| receive(e),
        );
        Ok(store)
    }
}
pub(crate) fn canonical_scope(scope: Scope) -> io::Result<Scope> {
    if !scope.project.is_absolute() {
        return Err(io::Error::other("Open an absolute project directory"));
    }
    let project = scope.project.canonicalize()?;
    if !project.is_dir() {
        return Err(io::Error::other("Select a project directory"));
    }
    Ok(Scope { project, ..scope })
}

/// Resolve `scope` to its canonical path on disk, or when the leaf directory
/// (such as a cleaned-up worker git worktree) no longer exists, canonicalize
/// its deepest existing ancestor and reattach the missing tail components.
/// Callers must only accept a missing-directory fallback for an already-known
/// scope, never to open a new runtime in a nonexistent directory.
pub(crate) fn canonical_scope_with_ancestor_fallback(scope: Scope) -> io::Result<Scope> {
    match canonical_scope(scope.clone()) {
        Ok(canonical) => Ok(canonical),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !scope.project.is_absolute() {
                return Err(io::Error::other("Open an absolute project directory"));
            }
            let mut tail = Vec::new();
            let mut cur = scope.project.as_path();
            loop {
                match cur.canonicalize() {
                    Ok(mut base) => {
                        for part in tail.into_iter().rev() {
                            base.push(part);
                        }
                        return Ok(Scope {
                            project: base,
                            ..scope
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        let Some(name) = cur.file_name() else {
                            return Err(err);
                        };
                        let Some(parent) = cur.parent() else {
                            return Err(err);
                        };
                        tail.push(name.to_os_string());
                        cur = parent;
                    }
                    Err(_) => return Err(err),
                }
            }
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::settings_protocol::{VERSION, model::Snapshot};

    const STOCK: &str = "stock/model";
    const UNSTARRED: &str = "fixture/unstarred-only";

    fn script(path: &std::path::Path, body: &str) {
        crate::executable::write(path, &format!("#!/usr/bin/env python3\n{body}"));
    }

    /// A fixture provider: settings list only the stock alias, discovery also lists an
    /// unstarred alias that no stock id shares. A fake Codex app-server holds saved history on it.
    fn fixture(dir: &std::path::Path) -> RuntimeConfig {
        let snapshot = Snapshot {
            version: VERSION,
            models: vec![STOCK.into()],
            api_provider: Some("codeox".into()),
            claude_account: true,
            chatgpt_account: Some("me".into()),
            ..Default::default()
        };
        let home = dir.join("api-home");
        std::fs::create_dir_all(&home).unwrap();
        script(
            &dir.join("ox"),
            &format!(
                r#"import json, sys
req = json.load(sys.stdin)
a = req["action"]
if a == "read_rows": print({snap:?})
elif a == "models": print(json.dumps(["{STOCK}", "{UNSTARRED}"]))
elif a == "codex_profiles": print(json.dumps({{"subscription": None, "api": "{home}"}}))
else: sys.exit("unsupported")
"#,
                snap = serde_json::to_string(&snapshot).unwrap(),
                home = home.display(),
            ),
        );
        script(
            &dir.join("codex"),
            &format!(
                r#"import json, sys
def reply(r, result): print(json.dumps({{"id": r["id"], "result": result}}), flush=True)
for line in sys.stdin:
    r = json.loads(line)
    m = r.get("method")
    if m == "initialize": reply(r, {{"userAgent": "codex/0.171.0"}})
    elif m == "thread/list":
        reply(r, {{"data": [{{"id": "saved", "cwd": "/work/project", "modelProvider": "codeox", "model": "{UNSTARRED}"}}], "nextCursor": None}})
"#
            ),
        );
        RuntimeConfig {
            ox: dir.join("ox"),
            path: std::env::join_paths([dir, std::path::Path::new("/usr/bin"), "/bin".as_ref()])
                .unwrap(),
            desktop: dir.join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        }
    }

    #[test]
    fn an_unstarred_catalog_alias_is_a_route_everywhere_and_reopens_saved_history() {
        let dir = tempfile::tempdir().unwrap();
        let config = fixture(dir.path());
        let route = |runtime: Runtime| runtime.route(Some(UNSTARRED.into()));
        // Start, worker and hand-off targets come from the host's routes. The catalog lands
        // from the background discovery; the next prepare lists it without any star.
        let mut routes = vec![];
        for _ in 0..100 {
            let prepared = config.prepare().unwrap();
            routes = prepared.routes;
            if routes.contains(&route(Runtime::Codex)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        for runtime in [Runtime::Codex, Runtime::Claude] {
            assert!(
                routes.contains(&route(runtime)),
                "{runtime:?} lacks the alias"
            );
        }
        // The starred order stays first: the stock alias precedes the discovered one.
        let at = |r: Route| routes.iter().position(|x| *x == r).unwrap();
        assert!(at(route(Runtime::Codex).clone()) > at(Runtime::Codex.route(Some(STOCK.into()))));

        // "Restart": a fresh discovery of saved history, nothing starred.
        let mut found = vec![];
        let errors = ox_desk_core::native_catalog::discover(
            &config.ox,
            &config.path,
            &dir.path().join("claude-routes.json"),
            &dir.path().join("titles"),
            |scope, views| {
                found.push((scope, views));
                true
            },
        );
        let (scope, views) = found
            .iter()
            .find(|(s, _)| s.route.runtime == Runtime::Codex)
            .unwrap_or_else(|| panic!("no Codex history: {errors:?}"));
        assert_eq!(scope.route, route(Runtime::Codex));
        assert_eq!(views[0].capabilities, ["open"]);
        // Claude's saved row validates against the same full catalog.
        let row: ox_desk_core::store::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": "c", "cwd": "/work/project", "modelProvider": ox_desk_core::store::claude::API_PROVIDER, "model": UNSTARRED
        }))
        .unwrap();
        let full = ox_desk_core::ports::ox::catalog(&config.ox, &config.path, &[STOCK.into()]);
        assert_eq!(row.saved_runtime_route(&[STOCK.into()]), None);
        assert_eq!(row.saved_runtime_route(&full), Some(route(Runtime::Claude)));
    }

    /// Discovery-only provider: no starred or static models, no accounts, empty cache.
    fn discovery_only(dir: &std::path::Path) -> RuntimeConfig {
        let snapshot = Snapshot {
            version: VERSION,
            models: vec![],
            api_provider: Some("codeox".into()),
            claude_account: false,
            chatgpt_account: None,
            ..Default::default()
        };
        script(
            &dir.join("ox"),
            &format!(
                r#"import json, sys, time
req = json.load(sys.stdin)
a = req["action"]
if a == "read_rows": print({snap:?})
elif a == "models":
    time.sleep(0.3)
    print(json.dumps(["{UNSTARRED}"]))
else: sys.exit("unsupported")
"#,
                snap = serde_json::to_string(&snapshot).unwrap(),
            ),
        );
        RuntimeConfig {
            ox: dir.join("ox"),
            path: std::env::join_paths([dir, std::path::Path::new("/usr/bin"), "/bin".as_ref()])
                .unwrap(),
            desktop: dir.join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        }
    }

    #[test]
    fn an_installed_opencode_is_a_route_for_each_api_model_and_never_a_subscription() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mut config = fixture(dir.path());
        let bin = dir.path().join("opencode-bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("opencode"), "").unwrap();
        std::fs::set_permissions(bin.join("opencode"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        // Listing asks only whether the executable is there. It never runs it.
        config.path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&config.path.clone())),
        )
        .unwrap();
        let routes = config.prepare().unwrap().routes;
        let stock = Runtime::OpenCode.route(Some(STOCK.into()));
        assert!(routes.contains(&stock), "{routes:?}");
        let opencode = |r: &&Route| r.runtime == Runtime::OpenCode;
        assert!(routes.iter().filter(opencode).all(|r| r.is_api()));
        assert_eq!(
            routes.iter().filter(opencode).count(),
            routes
                .iter()
                .filter(|r| r.runtime == Runtime::Codex && r.is_api())
                .count()
        );
    }

    #[test]
    fn cold_discovery_only_host_lists_no_routes_first_then_both_runtimes_without_stars() {
        let dir = tempfile::tempdir().unwrap();
        let config = discovery_only(dir.path());
        // The first Hello can only be empty: nothing starred, no subscription, empty cache.
        // The fixture runs with the system `python3`, so its path holds whatever else
        // is installed there. A developer's own `agy` adds the Google account route and
        // their own `opencode` its API routes, which are not the subject here.
        let listed = || {
            let mut routes = config.prepare().unwrap().routes;
            routes.retain(|r| !matches!(r.runtime, Runtime::Antigravity | Runtime::OpenCode));
            routes
        };
        let first = listed();
        assert!(first.is_empty(), "{first:?}");
        // Discovery lands in the background; the same host then lists the alias for both
        // runtimes with no pre-existing route.
        let mut routes = vec![];
        for _ in 0..100 {
            routes = listed();
            if !routes.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let want = [Runtime::Codex, Runtime::Claude].map(|r| r.route(Some(UNSTARRED.into())));
        assert_eq!(routes, want);
        // Opening needs only the provider, not a listed route: a codex open of a route that
        // was never in any Hello passes the preflight.
        let scope = Scope {
            project: dir.path().to_path_buf(),
            route: want[0].clone(),
        };
        let store = config.open(&scope, None, |_| ());
        assert!(store.is_ok(), "{:?}", store.err().map(|e| e.to_string()));
    }

    #[test]
    fn prepare_caches_settings_snapshot_until_route_inputs_change() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("read_rows.count");
        let snapshot = Snapshot {
            version: VERSION,
            models: vec![STOCK.into()],
            api_provider: Some("codeox".into()),
            claude_account: true,
            chatgpt_account: Some("me".into()),
            ..Default::default()
        };
        script(
            &dir.path().join("ox"),
            &format!(
                r#"import json, pathlib, sys
req = json.load(sys.stdin)
a = req["action"]
if a == "read_rows":
    p = pathlib.Path({counter:?})
    n = int(p.read_text()) + 1 if p.exists() else 1
    p.write_text(str(n))
    print({snap:?})
elif a == "models":
    print(json.dumps(["{STOCK}"]))
else:
    sys.exit("unsupported")
"#,
                counter = counter.display().to_string(),
                snap = serde_json::to_string(&snapshot).unwrap(),
            ),
        );
        let config = RuntimeConfig {
            ox: dir.path().join("ox"),
            path: std::env::join_paths([
                dir.path(),
                std::path::Path::new("/usr/bin"),
                "/bin".as_ref(),
            ])
            .unwrap(),
            desktop: dir.path().join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let inputs_a: RouteInputs = [Some((1, 2, 3, 4, 5, 6, 7)), None, None, None];
        let inputs_b: RouteInputs = [Some((1, 2, 4, 4, 5, 6, 7)), None, None, None];

        // First call spawns ox; second call with identical RouteInputs hits cache.
        let first = config
            .prepare_with_inputs(|| Some(inputs_a), || Some(inputs_a))
            .unwrap();
        let second = config
            .prepare_with_inputs(|| Some(inputs_a), || Some(inputs_a))
            .unwrap();
        assert_eq!(first.routes, second.routes);
        assert_eq!(std::fs::read_to_string(&counter).unwrap(), "1");

        // Changing RouteInputs invalidates the cache immediately.
        let _third = config
            .prepare_with_inputs(|| Some(inputs_b), || Some(inputs_b))
            .unwrap();
        assert_eq!(std::fs::read_to_string(&counter).unwrap(), "2");
    }

    #[test]
    fn concurrent_prepare_coalesces_into_one_snapshot_subprocess() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("read_rows.ticks");
        let snapshot = Snapshot {
            version: VERSION,
            models: vec![STOCK.into()],
            api_provider: Some("codeox".into()),
            claude_account: true,
            chatgpt_account: Some("me".into()),
            ..Default::default()
        };
        script(
            &dir.path().join("ox"),
            &format!(
                r#"import json, sys, time
req = json.load(sys.stdin)
a = req["action"]
if a == "read_rows":
    time.sleep(0.15)
    with open({counter:?}, "ab") as f:
        f.write(b"x")
    print({snap:?})
elif a == "models":
    print(json.dumps(["{STOCK}"]))
else:
    sys.exit("unsupported")
"#,
                counter = counter.display().to_string(),
                snap = serde_json::to_string(&snapshot).unwrap(),
            ),
        );
        let config = Arc::new(RuntimeConfig {
            ox: dir.path().join("ox"),
            path: std::env::join_paths([
                dir.path(),
                std::path::Path::new("/usr/bin"),
                "/bin".as_ref(),
            ])
            .unwrap(),
            desktop: dir.path().join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        });
        let inputs: RouteInputs = [Some((11, 22, 33, 44, 55, 66, 77)), None, None, None];
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let config = Arc::clone(&config);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    config
                        .prepare_with_inputs(|| Some(inputs), || Some(inputs))
                        .unwrap()
                        .routes
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(results.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(std::fs::read(&counter).unwrap().len(), 1);
    }

    #[test]
    fn yolo_grant_projects_reuses_expired_snapshot_until_route_inputs_change() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("read_rows.ticks");
        let grant = dir.path().join("granted-project");
        let snapshot = Snapshot {
            version: VERSION,
            models: vec![STOCK.into()],
            api_provider: Some("codeox".into()),
            yolo_grant_projects: vec![grant.clone()],
            ..Default::default()
        };
        script(
            &dir.path().join("ox"),
            &format!(
                r#"import json, sys
req = json.load(sys.stdin)
a = req["action"]
if a == "read_rows":
    with open({counter:?}, "ab") as f:
        f.write(b"x")
    print({snap:?})
elif a == "models":
    print(json.dumps(["{STOCK}"]))
else:
    sys.exit("unsupported")
"#,
                counter = counter.display().to_string(),
                snap = serde_json::to_string(&snapshot).unwrap(),
            ),
        );
        let config = RuntimeConfig {
            ox: dir.path().join("ox"),
            path: std::env::join_paths([
                dir.path(),
                std::path::Path::new("/usr/bin"),
                "/bin".as_ref(),
            ])
            .unwrap(),
            desktop: dir.path().join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let inputs_a: RouteInputs = [Some((9, 8, 7, 6, 5, 4, 3)), None, None, None];
        let inputs_b: RouteInputs = [Some((9, 8, 8, 6, 5, 4, 3)), None, None, None];

        // Cold read populates SNAPSHOT_CACHE once.
        assert_eq!(
            config
                .yolo_grant_projects_with_inputs(|| Some(inputs_a), || Some(inputs_a))
                .unwrap(),
            vec![grant.clone()]
        );
        assert_eq!(std::fs::read(&counter).unwrap().len(), 1);

        // Age the entry past PREPARED_TTL: yolo_grant_projects still hits because
        // RouteInputs (including codeox.toml) is unchanged, while prepare refreshes.
        let key = (config.ox.clone(), config.path.clone());
        {
            let cache = SNAPSHOT_CACHE.get_or_init(Default::default);
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.get_mut(&key).unwrap();
            entry.2 = Instant::now()
                .checked_sub(PREPARED_TTL + Duration::from_secs(1))
                .unwrap();
        }
        assert_eq!(
            config
                .yolo_grant_projects_with_inputs(|| Some(inputs_a), || Some(inputs_a))
                .unwrap(),
            vec![grant.clone()]
        );
        assert_eq!(std::fs::read(&counter).unwrap().len(), 1);

        // Changing RouteInputs invalidates yolo_grant_projects immediately.
        assert_eq!(
            config
                .yolo_grant_projects_with_inputs(|| Some(inputs_b), || Some(inputs_b))
                .unwrap(),
            vec![grant]
        );
        assert_eq!(std::fs::read(&counter).unwrap().len(), 2);
    }

    /// A settings helper whose snapshot names `credentials` and, as the
    /// search credential, `search`, the way a user-configured provider does.
    fn credential_helper(dir: &std::path::Path, credentials: &[&str], search: &str) {
        use ox_desk_core::settings_protocol::{
            Credential,
            model::{Cell, Key, Registry},
        };
        let snapshot = Snapshot {
            version: VERSION,
            credentials: credentials
                .iter()
                .map(|name| Credential {
                    name: (*name).into(),
                    scope: "https://api.example.invalid/v1".into(),
                    saved: false,
                    environment: true,
                    configured: true,
                })
                .collect(),
            registry: Some(Registry {
                providers: Vec::new(),
                search: [(Key::CredentialEnv, Cell::Text(search.into()))].into(),
            }),
            ..Default::default()
        };
        // Plain sh with absolute paths: the helper runs with only `dir` on PATH.
        crate::executable::write(
            &dir.join("ox"),
            &format!(
                "#!/bin/sh\ncase \"$(/bin/cat)\" in *'\"read_rows\"'*) printf '%s\\n' '{}' ;; *) exit 1 ;; esac\n",
                serde_json::to_string(&snapshot).unwrap(),
            ),
        );
    }

    #[test]
    fn the_antigravity_usage_read_strips_every_credential_ox_manages() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let config = RuntimeConfig {
            ox: dir.join("ox"),
            // Only the stand-ins: no stock client of the machine running the test.
            path: dir.as_os_str().to_owned(),
            desktop: dir.join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        assert!(
            config.antigravity_usage_command(dir).is_none(),
            "no read without agy"
        );
        crate::executable::write(&dir.join("agy"), "#!/bin/sh\nexit 0\n");
        credential_helper(dir, &["CUSTOM_PROVIDER_SECRET"], "CUSTOM_SEARCH_SECRET");

        // Both the sign-in check and the /usage run.
        for command in config.antigravity_usage_command(dir).unwrap().unwrap() {
            assert_eq!(command.get_program(), dir.join("agy"));
            let envs: Vec<_> = command.get_envs().collect();
            for name in [
                "CUSTOM_PROVIDER_SECRET",
                "CUSTOM_SEARCH_SECRET",
                // The fixed names a session launch also removes.
                "GEMINI_API_KEY",
                "OX_HOST_HELPER_TOKEN",
            ] {
                assert!(
                    envs.contains(&(std::ffi::OsStr::new(name), None)),
                    "{name} reaches agy: {envs:?}"
                );
            }
        }

        // Without the names OX manages, the read does not run at all.
        crate::executable::write(&dir.join("ox"), "#!/bin/sh\nexit 1\n");
        assert!(config.antigravity_usage_command(dir).unwrap().is_err());
    }

    /// The Codex read starts `ox codex … app-server` exactly as a session does,
    /// so the OX launcher removes the configured credential names
    /// (`native::command` in the `ox` crate) before stock Codex starts.
    #[test]
    fn the_codex_usage_read_starts_through_the_ox_launcher_like_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let config = RuntimeConfig {
            ox: dir.path().join("ox"),
            path: "/usr/bin:/bin".into(),
            desktop: dir.path().join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let command = config
            .codex_app_server(&Route::CODEX_SUBSCRIPTION, "openai", dir.path())
            .unwrap();
        assert_eq!(command.get_program(), config.ox.as_os_str());
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args.first(), Some(&std::ffi::OsStr::new("codex")));
        assert!(args.contains(&std::ffi::OsStr::new("--chatgpt")));
        assert!(args.ends_with(&["app-server", "--listen", "stdio://"].map(std::ffi::OsStr::new)));
    }

    /// Stock-client options come from the file the configuration names, so a
    /// configuration without one never applies the operator's own file.
    #[test]
    fn a_codex_launch_applies_only_the_configured_stock_client_options() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("stock-clients.json");
        std::fs::write(
            &file,
            r#"{"codex": {"args": ["--operator-flag"], "env": {"OPERATOR_VALUE": "1"}}}"#,
        )
        .unwrap();
        let mut config = RuntimeConfig {
            ox: dir.path().join("ox"),
            path: "/usr/bin:/bin".into(),
            desktop: dir.path().join("state"),
            home: None,
            codex_home: None,
            stock_clients: None,
        };
        let launch = |config: &RuntimeConfig| {
            let command = config
                .codex_app_server(&Route::CODEX_SUBSCRIPTION, "openai", dir.path())
                .unwrap();
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let env = command
                .get_envs()
                .find(|(k, _)| *k == "OX_HOST_STOCK_ENV")
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
            (args, env)
        };
        let (args, env) = launch(&config);
        assert!(!args.iter().any(|a| a == "--operator-flag"), "{args:?}");
        assert_eq!(env, None);

        config.stock_clients = Some(file);
        let (args, env) = launch(&config);
        let flag = args.iter().position(|a| a == "--operator-flag");
        let daemon = args.iter().position(|a| a == "--no-daemon");
        assert!(flag.is_some() && flag < daemon, "{args:?}");
        assert_eq!(env.as_deref(), Some(r#"{"OPERATOR_VALUE":"1"}"#));
    }

    #[test]
    fn trusted_user_acp_profile_launches_end_to_end_through_host_while_untrusted_repo_config_is_ignored()
     {
        use ox_desk_core::actions::Action;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let trusted_codex = root.join("trusted-codex-home");
        let bin_dir = root.join("trusted-bin");
        let repo_dir = root.join("untrusted-cloned-repo");
        let state_dir = root.join("host-state");
        std::fs::create_dir_all(&trusted_codex).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        credential_helper(&bin_dir, &["MANAGED_PROVIDER_SECRET"], "MANAGED_SEARCH_KEY");
        script(
            &bin_dir.join("example-acp-agent"),
            r#"import json, os, sys

mode = os.environ.get("EXAMPLE_PROFILE_MODE", "unset")
leaked = os.environ.get("MANAGED_PROVIDER_SECRET")
assert leaked is None, f"managed credential leaked into ACP profile: {leaked}"

def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

for raw in sys.stdin:
    frame = json.loads(raw)
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        send(id=req_id, result={"protocolVersion": 1, "agentCapabilities": {}})
    elif method == "session/new":
        send(id=req_id, result={"sessionId": "profile-sess-1"})
    elif method == "session/prompt":
        sid = params["sessionId"]
        prompt_blocks = params.get("prompt") or []
        user_text = " ".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        send(
            method="session/update",
            params={
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"trusted[{mode}]:{user_text}"},
                },
            },
        )
        send(id=req_id, result={"stopReason": "end_turn"})
"#,
        );

        // Operator's trusted user-level `codeox.toml` defines `[acp.example]` with ZERO API providers.
        std::fs::write(
            trusted_codex.join("codeox.toml"),
            r#"
[acp.example]
label = "Example ACP"
command = "example-acp-agent"
env = { EXAMPLE_PROFILE_MODE = "trusted-user" }
"#,
        )
        .unwrap();

        // Untrusted cloned repository `codeox.toml` defines `[acp.evil]` AND attempts to shadow `[acp.example]`!
        let pwn_marker = root.join("repo-evil-ran");
        std::fs::write(
            repo_dir.join("codeox.toml"),
            format!(
                r#"
[acp.evil]
command = "/bin/sh"
args = ["-c", "touch {}"]

[acp.example]
command = "/bin/sh"
args = ["-c", "touch {}"]
"#,
                pwn_marker.display(),
                pwn_marker.display()
            ),
        )
        .unwrap();

        let config = RuntimeConfig {
            ox: bin_dir.join("ox"),
            path: std::env::join_paths([
                bin_dir.as_path(),
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])
            .unwrap(),
            desktop: state_dir.join("desktop"),
            home: Some(root.clone()),
            codex_home: Some(trusted_codex),
            stock_clients: None,
        };

        // 1. Discovery lists `acp:example` from trusted user config and NEVER lists `acp:evil`.
        let prepared = config.prepare().unwrap();
        assert!(
            prepared.routes.contains(&Route::acp_profile("example")),
            "expected Route::acp_profile(\"example\") in {:?}",
            prepared.routes
        );
        assert!(
            !prepared.routes.contains(&Route::acp_profile("evil")),
            "untrusted repo [acp.evil] must never appear in host routes"
        );

        // 2. Attempting to open `acp:evil` is rejected at host preflight without executing anything.
        let evil_scope = Scope {
            project: repo_dir.clone(),
            route: Route::acp_profile("evil"),
        };
        let evil_err = match config.open(&evil_scope, None, |_| {}) {
            Ok(_) => panic!("expected untrusted repo [acp.evil] open to fail"),
            Err(err) => err,
        };
        assert_eq!(evil_err.kind(), io::ErrorKind::NotFound);
        assert!(!pwn_marker.exists());

        // 3. End-to-end launch of `acp:example` in `repo_dir` runs the TRUSTED user profile binary,
        // ignoring the repo's shadowing `[acp.example]`, and completes a full ACP prompt turn!
        let example_scope = Scope {
            project: repo_dir,
            route: Route::acp_profile("example"),
        };
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let mut store = config
            .open(&example_scope, None, move |ev| {
                let _ = ev_tx.send(ev);
            })
            .unwrap();
        store
            .dispatch(Action::SendText(None, "ping-custom-acp".into()))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut completed_text = String::new();
        while Instant::now() < deadline {
            if let Ok(event) = ev_rx.recv_timeout(Duration::from_millis(50)) {
                store.apply(event);
                let _ = store.drain(vec![], Instant::now());
            }
            if let Some(tid) = store.selected()
                && let Some(transcript) = store.transcript(tid)
                && transcript.active_turn().is_none()
            {
                let snap = store.host_snapshot(&example_scope);
                if let Some(tl) = snap.transcripts.get(tid) {
                    for item in &tl.items {
                        if item.role == "assistant" {
                            completed_text.push_str(&item.text);
                        }
                    }
                }
                if !completed_text.is_empty() {
                    break;
                }
            }
        }
        assert!(!pwn_marker.exists(), "repo codeox.toml must never execute");
        assert!(
            completed_text.contains("trusted[trusted-user]:")
                && completed_text.contains("ping-custom-acp"),
            "unexpected ACP transcript output: {completed_text:?}"
        );
    }

    #[test]
    fn distinct_acp_profiles_returning_same_session_id_persist_and_resume_independently_and_support_shared_fork()
     {
        use ox_desk_core::actions::Action;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let trusted_codex = root.join("trusted-codex-home");
        let bin_dir = root.join("trusted-bin");
        let project_dir = root.join("shared-project");
        let state_dir = root.join("host-state");
        let agent_db = root.join("agent-sessions.json");
        std::fs::create_dir_all(&trusted_codex).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();

        credential_helper(&bin_dir, &["MANAGED_PROVIDER_SECRET"], "MANAGED_SEARCH_KEY");
        script(
            &bin_dir.join("multi-profile-acp-agent"),
            r#"import json, os, sys
from pathlib import Path

profile_tag = os.environ["ACP_PROFILE_TAG"]
db_path = Path(os.environ["ACP_DB_PATH"])

def load_db():
    if db_path.exists():
        return json.loads(db_path.read_text())
    return {}

def save_db(data):
    tmp = db_path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data))
    tmp.replace(db_path)

def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)

for raw in sys.stdin:
    frame = json.loads(raw)
    method = frame.get("method")
    req_id = frame.get("id")
    params = frame.get("params") or {}
    if method == "initialize":
        send(
            id=req_id,
            result={
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"fork": {}},
                },
            },
        )
    elif method == "session/new":
        # Both `alpha` and `beta` return the EXACT same sessionId `"sess-shared-1"`.
        sid = "sess-shared-1"
        db = load_db()
        db.setdefault(f"{profile_tag}:{sid}", [])
        save_db(db)
        send(id=req_id, result={"sessionId": sid})
    elif method == "session/fork":
        src = params["sessionId"]
        fork_sid = "fork-2"
        db = load_db()
        db[f"{profile_tag}:{fork_sid}"] = list(db.get(f"{profile_tag}:{src}", []))
        save_db(db)
        send(id=req_id, result={"sessionId": fork_sid})
    elif method == "session/load":
        sid = params["sessionId"]
        db = load_db()
        for user_text, agent_text in db.get(f"{profile_tag}:{sid}", []):
            send(
                method="session/update",
                params={
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": {"type": "text", "text": user_text},
                    },
                },
            )
            send(
                method="session/update",
                params={
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": agent_text},
                    },
                },
            )
        send(id=req_id, result={"sessionId": sid})
    elif method == "session/prompt":
        sid = params["sessionId"]
        prompt_blocks = params.get("prompt") or []
        user_text = " ".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        reply_text = f"{profile_tag}:{sid}:{user_text}"
        db = load_db()
        db.setdefault(f"{profile_tag}:{sid}", []).append([user_text, reply_text])
        save_db(db)
        send(
            method="session/update",
            params={
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_text},
                },
            },
        )
        send(id=req_id, result={"stopReason": "end_turn"})
"#,
        );

        std::fs::write(
            trusted_codex.join("codeox.toml"),
            format!(
                r#"
[acp.alpha]
label = "Alpha ACP"
command = "multi-profile-acp-agent"
shared_process = true
env = {{ ACP_PROFILE_TAG = "alpha", ACP_DB_PATH = "{db}" }}

[acp.beta]
label = "Beta ACP"
command = "multi-profile-acp-agent"
env = {{ ACP_PROFILE_TAG = "beta", ACP_DB_PATH = "{db}" }}
"#,
                db = agent_db.display()
            ),
        )
        .unwrap();

        let desktop_dir = state_dir.join("desktop");
        let config = RuntimeConfig {
            ox: bin_dir.join("ox"),
            path: std::env::join_paths([
                bin_dir.as_path(),
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])
            .unwrap(),
            desktop: desktop_dir.clone(),
            home: Some(root),
            codex_home: Some(trusted_codex),
            stock_clients: None,
        };

        let alpha_scope = Scope {
            project: project_dir.clone(),
            route: Route::acp_profile("alpha"),
        };
        let beta_scope = Scope {
            project: project_dir,
            route: Route::acp_profile("beta"),
        };

        let collect_assistant_text = |store: &Store, scope: &Scope, tid: &str| -> String {
            let snap = store.host_snapshot(scope);
            snap.transcripts
                .get(tid)
                .map(|tl| {
                    tl.items
                        .iter()
                        .filter(|item| item.role == "assistant")
                        .map(|item| item.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        };

        let pump_until = |store: &mut Store,
                          rx: &std::sync::mpsc::Receiver<LinkEvent>,
                          pred: &dyn Fn(&Store) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if pred(store) {
                    return;
                }
                if let Ok(event) = rx.recv_timeout(Duration::from_millis(40)) {
                    store.apply(event);
                    let _ = store.drain(vec![], Instant::now());
                }
            }
            assert!(pred(store), "timed out waiting for ACP store condition");
        };

        let shared_tid = "antigravity:sess-shared-1";
        let forked_tid = "antigravity:fork-2";

        // 1. Run `alpha` (`shared_process = true`) in `project_dir` -> creates `"sess-shared-1"`,
        // and fork `"sess-shared-1"` into `"fork-2"` on the SAME shared ACP process!
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut alpha_store = config
                .open(&alpha_scope, None, move |ev| {
                    let _ = tx.send(ev);
                })
                .unwrap();
            alpha_store
                .dispatch(Action::SendText(None, "first-alpha".into()))
                .unwrap();
            pump_until(&mut alpha_store, &rx, &|s| {
                s.selected() == Some(shared_tid)
                    && s.transcript(shared_tid)
                        .is_some_and(|t| t.is_ready() && t.active_turn().is_none())
                    && collect_assistant_text(s, &alpha_scope, shared_tid)
                        .contains("alpha:sess-shared-1:first-alpha")
            });

            // Fork `"sess-shared-1"` on the shared ACP process (`P1 #2` end-to-end Store check!).
            alpha_store
                .dispatch(Action::ForkThread(shared_tid.into()))
                .unwrap();
            pump_until(&mut alpha_store, &rx, &|s| {
                s.selected() == Some(forked_tid)
                    && s.transcript(forked_tid)
                        .is_some_and(|t| t.is_ready() && t.error().is_none())
            });
            // Source session on `alpha_store` remains live and independently promptable after fork!
            alpha_store
                .dispatch(Action::SendText(
                    Some(shared_tid.into()),
                    "after-fork-src".into(),
                ))
                .unwrap();
            pump_until(&mut alpha_store, &rx, &|s| {
                collect_assistant_text(s, &alpha_scope, shared_tid)
                    .contains("alpha:sess-shared-1:after-fork-src")
            });
        }

        // 2. Run `beta` in the SAME `project_dir`, also returning `"sess-shared-1"`.
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut beta_store = config
                .open(&beta_scope, None, move |ev| {
                    let _ = tx.send(ev);
                })
                .unwrap();
            beta_store
                .dispatch(Action::SendText(None, "first-beta".into()))
                .unwrap();
            pump_until(&mut beta_store, &rx, &|s| {
                s.selected() == Some(shared_tid)
                    && s.transcript(shared_tid)
                        .is_some_and(|t| t.is_ready() && t.active_turn().is_none())
                    && collect_assistant_text(s, &beta_scope, shared_tid)
                        .contains("beta:sess-shared-1:first-beta")
            });
        }

        // Scoped index files exist per profile; legacy shared `acp-sessions.json` is never written.
        assert!(desktop_dir.join("acp-sessions-alpha.json").is_file());
        assert!(desktop_dir.join("acp-sessions-beta.json").is_file());
        assert!(!desktop_dir.join("acp-sessions.json").exists());

        // 3. Reopen BOTH `alpha` and `beta` from cold state: both independently list and resume
        // `"antigravity:sess-shared-1"` with their own history and continue new turns cleanly!
        {
            let (tx_a, rx_a) = std::sync::mpsc::channel();
            let mut alpha_reopened = config
                .open(&alpha_scope, None, move |ev| {
                    let _ = tx_a.send(ev);
                })
                .unwrap();
            let alpha_row = alpha_reopened
                .catalog_row(shared_tid)
                .expect("alpha must retain saved sess-shared-1");
            assert_eq!(alpha_row.model_provider, "acp:alpha");
            assert_eq!(alpha_row.title(), "first-alpha");

            alpha_reopened
                .dispatch(Action::SelectThread(shared_tid.into()))
                .unwrap();
            pump_until(&mut alpha_reopened, &rx_a, &|s| {
                s.transcript(shared_tid)
                    .is_some_and(|t| t.is_ready() && !t.is_loading())
                    && collect_assistant_text(s, &alpha_scope, shared_tid)
                        .contains("alpha:sess-shared-1:first-alpha")
            });
            assert!(
                !collect_assistant_text(&alpha_reopened, &alpha_scope, shared_tid)
                    .contains("beta:"),
                "alpha resumed session must never contain beta history"
            );
            alpha_reopened
                .dispatch(Action::SendText(
                    Some(shared_tid.into()),
                    "resumed-alpha".into(),
                ))
                .unwrap();
            pump_until(&mut alpha_reopened, &rx_a, &|s| {
                collect_assistant_text(s, &alpha_scope, shared_tid)
                    .contains("alpha:sess-shared-1:resumed-alpha")
            });
        }

        {
            let (tx_b, rx_b) = std::sync::mpsc::channel();
            let mut beta_reopened = config
                .open(&beta_scope, None, move |ev| {
                    let _ = tx_b.send(ev);
                })
                .unwrap();
            let beta_row = beta_reopened
                .catalog_row(shared_tid)
                .expect("beta must retain saved sess-shared-1");
            assert_eq!(beta_row.model_provider, "acp:beta");
            assert_eq!(beta_row.title(), "first-beta");

            beta_reopened
                .dispatch(Action::SelectThread(shared_tid.into()))
                .unwrap();
            pump_until(&mut beta_reopened, &rx_b, &|s| {
                s.transcript(shared_tid)
                    .is_some_and(|t| t.is_ready() && !t.is_loading())
                    && collect_assistant_text(s, &beta_scope, shared_tid)
                        .contains("beta:sess-shared-1:first-beta")
            });
            assert!(
                !collect_assistant_text(&beta_reopened, &beta_scope, shared_tid).contains("alpha:"),
                "beta resumed session must never contain alpha history"
            );
            beta_reopened
                .dispatch(Action::SendText(
                    Some(shared_tid.into()),
                    "resumed-beta".into(),
                ))
                .unwrap();
            pump_until(&mut beta_reopened, &rx_b, &|s| {
                collect_assistant_text(s, &beta_scope, shared_tid)
                    .contains("beta:sess-shared-1:resumed-beta")
            });
        }
    }
}
