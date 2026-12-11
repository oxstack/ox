//! The OX helper owns provider storage, configuration locks and credentials.
use crate::settings_protocol::{
    ModelEfforts, Request, VERSION,
    model::{Cell, Key, Snapshot},
};
use serde::de::DeserializeOwned;
use std::{
    collections::{BTreeSet, HashMap},
    ffi::{OsStr, OsString},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

const LOCAL_SETTINGS_TIMEOUT: Duration = Duration::from_secs(15);
const NETWORK_SETTINGS_TIMEOUT: Duration = Duration::from_secs(30);

fn request_timeout(request: &Request) -> Duration {
    match request {
        Request::Models
        | Request::ProviderModels { .. }
        | Request::DiscoverProviderModels { .. }
        | Request::ProbeProvider { .. }
        | Request::TestProvider { .. }
        | Request::ModelContexts
        | Request::ModelEfforts => NETWORK_SETTINGS_TIMEOUT,
        _ => LOCAL_SETTINGS_TIMEOUT,
    }
}

pub fn request<T: DeserializeOwned>(
    ox: &Path,
    path: &OsStr,
    request: Request,
) -> Result<T, String> {
    request_ref(ox, path, &request)
}
pub fn request_ref<T: DeserializeOwned>(
    ox: &Path,
    path: &OsStr,
    request: &Request,
) -> Result<T, String> {
    let result = request_ref_with_timeout(ox, path, request, request_timeout(request));
    if result.is_ok() && !is_read_only_request(request) {
        invalidate_credential_env_keys_cache();
    }
    result
}

fn is_read_only_request(request: &Request) -> bool {
    matches!(
        request,
        Request::ReadRows
            | Request::Models
            | Request::ProviderModels { .. }
            | Request::DiscoverProviderModels { .. }
            | Request::ProbeProvider { .. }
            | Request::TestProvider { .. }
            | Request::ModelContexts
            | Request::ModelEfforts
    )
}
fn request_ref_with_timeout<T: DeserializeOwned>(
    ox: &Path,
    path: &OsStr,
    request: &Request,
    timeout: Duration,
) -> Result<T, String> {
    let mut child = process(ox, path)
        .arg("--ox-desktop-settings-v1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not open the OX settings service: {e}"))?;
    let mut input = child.stdin.take().expect("stdin is piped");
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // Drain stdout and stderr concurrently so a large response cannot block the
    // child on a full OS pipe buffer while we wait with a bounded deadline.
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).map(|_| buf)
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stderr.read_to_end(&mut buf).map(|_| buf)
    });
    let write = serde_json::to_writer(&mut input, &request)
        .and_then(|_| input.flush().map_err(serde_json::Error::io));
    drop(input);
    let deadline = Instant::now() + timeout;
    let mut step = Duration::from_millis(1);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "Timed out waiting for the OX settings service after {}ms.",
                    timeout.as_millis()
                ));
            }
            None => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(step.min(remaining));
                step = (step * 2).min(Duration::from_millis(25));
            }
        }
    };
    let stdout = out_reader
        .join()
        .map_err(|_| "The OX settings service stdout reader panicked.".to_owned())?
        .map_err(|e| e.to_string())?;
    let stderr = err_reader
        .join()
        .map_err(|_| "The OX settings service stderr reader panicked.".to_owned())?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(String::from_utf8_lossy(&stderr).trim().to_owned());
    }
    write.map_err(|e| e.to_string())?;
    serde_json::from_slice(&stdout)
        .map_err(|_| "The OX executable returned an incompatible settings response.".into())
}

pub fn snapshot(ox: &Path, path: &OsStr) -> Result<Snapshot, String> {
    let settings: Snapshot = request(ox, path, Request::ReadRows)?;
    if settings.version != VERSION {
        return Err(format!(
            "The OX helper speaks settings protocol {}. This desktop requires version {VERSION}.",
            settings.version
        ));
    }
    Ok(settings)
}

/// `base` (the settings snapshot's static and starred aliases, starred first) followed by every
/// other alias the providers list. Stars only order the list; a discovered alias that nobody
/// starred is as usable as any other.
pub fn merge_catalog(base: &[String], discovered: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut all = base.to_vec();
    let mut seen: std::collections::HashSet<String> = all.iter().cloned().collect();
    all.extend(discovered.into_iter().filter(|m| seen.insert(m.clone())));
    all
}

/// The full catalog behind `base`. Discovery asks the providers, so a failure keeps `base`.
pub fn catalog(ox: &Path, path: &OsStr, base: &[String]) -> Vec<String> {
    let discovered: Vec<String> = request(ox, path, Request::Models).unwrap_or_default();
    merge_catalog(base, discovered)
}

/// Both the settings port and native runtime jobs use the same companion and child PATH.
pub(crate) fn process(ox: &Path, path: &OsStr) -> Command {
    let mut cmd = Command::new(ox);
    cmd.env("PATH", path);
    cmd
}

/// Configured reasoning effort levels per alias from a settings snapshot.
pub fn model_efforts_from_snapshot(settings: &Snapshot) -> HashMap<String, ModelEfforts> {
    let mut out = HashMap::new();
    let Some(registry) = &settings.registry else {
        return out;
    };
    for provider in &registry.providers {
        for model in &provider.models {
            let Some(Cell::List(efforts)) = model.get(&Key::ReasoningEfforts) else {
                continue;
            };
            if efforts.is_empty() {
                continue;
            }
            let alias = match model.get(&Key::Alias) {
                Some(Cell::Text(alias)) if !alias.is_empty() => alias.clone(),
                _ => match model.get(&Key::Id) {
                    Some(Cell::Text(id)) if !id.is_empty() => format!("{}/{id}", provider.id),
                    _ => continue,
                },
            };
            let default = match model.get(&Key::DefaultReasoningEffort) {
                Some(Cell::Text(level)) if efforts.iter().any(|candidate| candidate == level) => {
                    Some(level.clone())
                }
                _ => None,
            };
            out.insert(
                alias,
                ModelEfforts {
                    efforts: efforts.clone(),
                    default,
                },
            );
        }
    }
    out
}

#[derive(Clone, PartialEq, Eq)]
struct CredentialKeysFingerprint {
    ox: PathBuf,
    path: OsString,
    ox_meta: Option<(u64, Option<SystemTime>)>,
    codex_home: Option<OsString>,
    home: Option<OsString>,
    config_files: [Option<(u64, Option<SystemTime>)>; 3],
}

fn file_stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn credential_keys_fingerprint(ox: &Path, path: &OsStr) -> CredentialKeysFingerprint {
    let codex_home = std::env::var_os("CODEX_HOME");
    let home = std::env::var_os("HOME");
    let dir = codex_home
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| PathBuf::from(h).join(".codex")));
    let config_files = match dir {
        Some(dir) => [
            file_stamp(&dir.join("codeox.toml")),
            file_stamp(&dir.join("config.toml")),
            file_stamp(&dir.join("ox-keys.json")),
        ],
        None => [None, None, None],
    };
    CredentialKeysFingerprint {
        ox: ox.to_path_buf(),
        path: path.to_os_string(),
        ox_meta: file_stamp(ox),
        codex_home,
        home,
        config_files,
    }
}

type CredentialKeysCache = Option<(CredentialKeysFingerprint, Instant, Vec<String>)>;

const CREDENTIAL_KEYS_TTL: Duration = Duration::from_secs(30);

static CREDENTIAL_KEYS_CACHE: OnceLock<Mutex<CredentialKeysCache>> = OnceLock::new();

fn credential_keys_cache() -> &'static Mutex<CredentialKeysCache> {
    CREDENTIAL_KEYS_CACHE.get_or_init(|| Mutex::new(None))
}

fn invalidate_credential_env_keys_cache() {
    if let Ok(mut guard) = credential_keys_cache().lock() {
        *guard = None;
    }
}

/// Every credential environment variable name OX manages (saved keys, provider
/// `env_key`s, search `env_key`, and legacy `env_key`), obtained via the typed
/// OX settings port rather than opening Codex-owned files directly.
///
/// Results are cached in memory for a short window and invalidated immediately
/// when `ox`, `PATH`, `CODEX_HOME`/`HOME` config files change, or any mutating
/// settings request succeeds, avoiding spawning `ox --ox-desktop-settings-v1`
/// on every Antigravity session open/resume/fork.
pub fn managed_credential_env_keys(ox: &Path, path: &OsStr) -> Result<Vec<String>, String> {
    let fingerprint = credential_keys_fingerprint(ox, path);
    if let Ok(guard) = credential_keys_cache().lock()
        && let Some((cached_fp, cached_at, cached_keys)) = guard.as_ref()
        && cached_at.elapsed() < CREDENTIAL_KEYS_TTL
        && cached_fp == &fingerprint
    {
        return Ok(cached_keys.clone());
    }
    let settings = snapshot(ox, path)?;
    let keys = credential_env_keys_from_snapshot(&settings);
    if let Ok(mut guard) = credential_keys_cache().lock() {
        *guard = Some((fingerprint, Instant::now(), keys.clone()));
    }
    Ok(keys)
}

fn credential_env_keys_from_snapshot(settings: &Snapshot) -> Vec<String> {
    let mut keys = BTreeSet::new();
    let mut push = |key: &str| {
        if !key.is_empty() && !key.contains(['=', '\0']) {
            keys.insert(key.to_owned());
        }
    };
    for cred in &settings.credentials {
        push(&cred.name);
    }
    if let Some(registry) = &settings.registry {
        for provider in &registry.providers {
            if let Some(Cell::Text(key)) = provider.fields.get(&Key::CredentialEnv) {
                push(key);
            }
        }
        if let Some(Cell::Text(key)) = registry.search.get(&Key::CredentialEnv) {
            push(key);
        }
    }
    if let Some(legacy) = &settings.legacy
        && let Some(Cell::Text(key)) = legacy.fields.get(&Key::CredentialEnv)
    {
        push(key);
    }
    keys.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_protocol::{
        Credential,
        model::{Legacy, ProviderRow, Registry},
    };
    use std::collections::BTreeMap;

    #[test]
    fn extracts_deduplicated_managed_credential_env_keys_from_snapshot() {
        let mut provider_fields = BTreeMap::new();
        provider_fields.insert(
            Key::CredentialEnv,
            Cell::Text("CUSTOM_PROVIDER_SECRET".into()),
        );
        let mut search = BTreeMap::new();
        search.insert(Key::CredentialEnv, Cell::Text("SEARCH_SECRET_KEY".into()));
        let mut legacy_fields = BTreeMap::new();
        legacy_fields.insert(Key::CredentialEnv, Cell::Text("LEGACY_KEY".into()));
        let snapshot = Snapshot {
            version: VERSION,
            credentials: vec![
                Credential {
                    name: "SAVED_ONLY_KEY".into(),
                    scope: "https://api.example/v1".into(),
                    saved: true,
                    environment: false,
                    configured: true,
                },
                Credential {
                    name: "CUSTOM_PROVIDER_SECRET".into(),
                    scope: "https://api.example/v1".into(),
                    saved: false,
                    environment: true,
                    configured: true,
                },
            ],
            registry: Some(Registry {
                providers: vec![ProviderRow {
                    id: "custom".into(),
                    fields: provider_fields,
                    models: Vec::new(),
                }],
                search,
            }),
            legacy: Some(Legacy {
                id: "legacy".into(),
                model: None,
                fields: legacy_fields,
            }),
            ..Default::default()
        };
        assert_eq!(
            credential_env_keys_from_snapshot(&snapshot),
            vec![
                "CUSTOM_PROVIDER_SECRET",
                "LEGACY_KEY",
                "SAVED_ONLY_KEY",
                "SEARCH_SECRET_KEY",
            ]
        );
    }

    #[test]
    fn request_ref_times_out_and_kills_stalled_settings_helper() {
        let dir = tempfile::tempdir().unwrap();
        let ox = dir.path().join("stalled-ox");
        crate::executable::write(&ox, "#!/bin/sh\nsleep 30\n");
        let start = Instant::now();
        let err = match request_ref_with_timeout::<Snapshot>(
            &ox,
            OsStr::new("/usr/bin:/bin"),
            &Request::ReadRows,
            Duration::from_millis(150),
        ) {
            Err(err) => err,
            Ok(_) => panic!("expected stalled helper to time out"),
        };
        assert!(
            err.contains("Timed out"),
            "expected timeout error, got: {err}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "stalled helper must be killed promptly, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn managed_credential_env_keys_caches_repeated_calls_and_invalidates_on_helper_change() {
        let dir = tempfile::tempdir().unwrap();
        let ox = dir.path().join("counting-ox");
        let count_file = dir.path().join("hits");
        let payload = serde_json::to_string(&Snapshot {
            version: VERSION,
            credentials: vec![Credential {
                name: "CACHED_KEY".into(),
                scope: "s".into(),
                saved: true,
                environment: false,
                configured: true,
            }],
            ..Default::default()
        })
        .unwrap();
        let payload_file = dir.path().join("snapshot.json");
        std::fs::write(&payload_file, payload).unwrap();
        let script = format!(
            "#!/bin/sh\necho x >> \"{}\"\ncat >/dev/null\ncat \"{}\"\n",
            count_file.display(),
            payload_file.display(),
        );
        crate::executable::write(&ox, &script);
        let path = OsStr::new("/usr/bin:/bin");

        let first = managed_credential_env_keys(&ox, path).unwrap();
        let second = managed_credential_env_keys(&ox, path).unwrap();
        assert_eq!(first, vec!["CACHED_KEY"]);
        assert_eq!(second, vec!["CACHED_KEY"]);
        let hits = std::fs::read_to_string(&count_file)
            .unwrap()
            .lines()
            .count();
        assert_eq!(hits, 1, "second call should hit in-memory cache");

        // Explicit invalidation forces a fresh helper invocation.
        invalidate_credential_env_keys_cache();
        let third = managed_credential_env_keys(&ox, path).unwrap();
        assert_eq!(third, vec!["CACHED_KEY"]);
        let hits = std::fs::read_to_string(&count_file)
            .unwrap()
            .lines()
            .count();
        assert_eq!(hits, 2, "invalidated cache must re-query helper");
    }
}
