//! One-turn design consultations through the official, signed-in Antigravity CLI.
use super::{
    Delegate, MAX_ANSWER_BYTES, MAX_REPLY_BYTES, Service, consult_timeout, jobs::WorkerProcess,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const MODELS_CACHE_FILE: &str = "antigravity-models.json";
const MODELS_CACHE_TTL_SECONDS: i64 = 6 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ModelEntry {
    id: String,
    display: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct InstalledClient {
    path: PathBuf,
    len: u64,
    modified_secs: u64,
    modified_nanos: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ModelsCacheFile {
    runtime: String,
    env_key: String,
    installed_client: InstalledClient,
    fetched_at: i64,
    models: Vec<ModelEntry>,
}

#[derive(Clone)]
struct MemModelsCache {
    home: PathBuf,
    env_key: String,
    installed_client: InstalledClient,
    fetched_at: i64,
    models: Vec<ModelEntry>,
}

fn mem_models_cache() -> &'static Mutex<Option<MemModelsCache>> {
    static CACHE: OnceLock<Mutex<Option<MemModelsCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn cache_fresh(fetched_at: i64, at: i64) -> bool {
    fetched_at <= at && at - fetched_at < MODELS_CACHE_TTL_SECONDS
}

fn installed_client(program: &Path) -> Option<InstalledClient> {
    let path = program.canonicalize().ok()?;
    let meta = path.metadata().ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(InstalledClient {
        path,
        len: meta.len(),
        modified_secs: modified.as_secs(),
        modified_nanos: modified.subsec_nanos(),
    })
}

/// A non-identifying hash of the environment locations `agy` uses for auth state.
fn env_key() -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        ctx.update(key.as_bytes());
        ctx.update(&[0]);
        if let Some(val) = std::env::var_os(key) {
            ctx.update(val.as_encoded_bytes());
        }
        ctx.update(&[0xff]);
    }
    let digest = ctx.finish();
    hex::encode(&digest.as_ref()[..12])
}

fn parse_models_output(bytes: &[u8]) -> Vec<ModelEntry> {
    let mut entries = Vec::new();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some((id, display)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let display = display.trim();
        if crate::claude_models::valid_model(id) && !display.is_empty() {
            entries.push(ModelEntry {
                id: id.to_owned(),
                display: display.to_owned(),
            });
        }
    }
    entries
}

fn filter_model_rows(entries: &[ModelEntry], query: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    for entry in entries {
        let searchable =
            format!("antigravity google {} {}", entry.id, entry.display).to_lowercase();
        if query
            .split_whitespace()
            .all(|word| searchable.contains(word))
        {
            rows.push(json!({
                "model": entry.id,
                "display_name": entry.display,
                "runtime": "antigravity",
                "billing": "Antigravity account",
                "tools": ["ask_ox_antigravity", "start_ox_worker"],
                "tool": "ask_ox_antigravity",
            }));
        }
    }
    rows
}

fn cached_models(home: &Path, program: &Path) -> Option<Vec<ModelEntry>> {
    let installed = installed_client(program)?;
    let key = env_key();
    let at = now_secs();
    if let Ok(guard) = mem_models_cache().lock()
        && let Some(entry) = guard.as_ref()
        && entry.home == home
        && entry.env_key == key
        && entry.installed_client == installed
        && cache_fresh(entry.fetched_at, at)
        && !entry.models.is_empty()
    {
        return Some(entry.models.clone());
    }
    let text = std::fs::read_to_string(home.join(MODELS_CACHE_FILE)).ok()?;
    let file: ModelsCacheFile = serde_json::from_str(&text).ok()?;
    if file.runtime != "antigravity"
        || file.env_key != key
        || file.installed_client != installed
        || !cache_fresh(file.fetched_at, at)
        || file.models.is_empty()
    {
        return None;
    }
    if let Ok(mut guard) = mem_models_cache().lock() {
        *guard = Some(MemModelsCache {
            home: home.to_path_buf(),
            env_key: key,
            installed_client: installed,
            fetched_at: file.fetched_at,
            models: file.models.clone(),
        });
    }
    Some(file.models)
}

fn remember_models(home: &Path, program: &Path, models: &[ModelEntry]) {
    if models.is_empty() {
        return;
    }
    let Some(installed) = installed_client(program) else {
        return;
    };
    let key = env_key();
    let fetched_at = now_secs();
    if let Ok(mut guard) = mem_models_cache().lock() {
        *guard = Some(MemModelsCache {
            home: home.to_path_buf(),
            env_key: key.clone(),
            installed_client: installed.clone(),
            fetched_at,
            models: models.to_vec(),
        });
    }
    let file = ModelsCacheFile {
        runtime: "antigravity".to_owned(),
        env_key: key,
        installed_client: installed,
        fetched_at,
        models: models.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&file) {
        let _ = crate::setup::write_config_atomic(&home.join(MODELS_CACHE_FILE), &text);
    }
}

pub(crate) fn installed() -> bool {
    executable().is_some()
}

pub(super) fn executable() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("agy"))
        .find(|file| {
            file.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

// Only forward host environment variables needed by the stock Antigravity CLI,
// keeping configured API provider credentials out of Google's client process.
pub(super) fn configure_env(command: &mut Command) {
    command.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "https_proxy",
        "http_proxy",
        "no_proxy",
        "AGY_CLI_DISABLE_AUTO_UPDATE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

// A fresh working directory keeps the originating checkout and its instructions
// out of the consultation. Only forward environment needed by the host CLI.
async fn run(
    program: &Path,
    args: &[&str],
    input: Option<String>,
    deadline: Duration,
) -> Result<(bool, Vec<u8>), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut command = Command::new(program);
    command.args(args).current_dir(dir.path());
    configure_env(&mut command);
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    let mut process = WorkerProcess::spawn(command).map_err(|e| e.to_string())?;
    tokio::time::timeout(deadline, async {
        let mut stdout = process
            .child
            .stdout
            .take()
            .expect("piped stdout")
            .take(MAX_REPLY_BYTES as u64 + 1);
        let mut bytes = Vec::new();
        let send = async {
            if let Some(input) = input {
                let mut stdin = process.child.stdin.take().expect("piped stdin");
                stdin.write_all(input.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        tokio::try_join!(send, stdout.read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_REPLY_BYTES {
            return Err("Antigravity output exceeded the worker reply limit.".into());
        }
        let status = process.wait().await.map_err(|e| e.to_string())?;
        Ok((status.success(), bytes))
    })
    .await
    .map_err(|_| "Antigravity timed out.".to_owned())?
}

pub(super) async fn models(
    home: &Path,
    program: &Path,
    query: &str,
    refresh: bool,
) -> Result<Vec<Value>, String> {
    if !refresh && let Some(entries) = cached_models(home, program) {
        return Ok(filter_model_rows(&entries, query));
    }
    let (ok, bytes) = run(program, &["models"], None, Duration::from_secs(10)).await?;
    if !ok || bytes.is_empty() {
        return Err("Antigravity could not list models. Run agy models on the host and sign in with agy acp --login if prompted.".into());
    }
    let entries = parse_models_output(&bytes);
    if !entries.is_empty() {
        let home = home.to_path_buf();
        let program = program.to_path_buf();
        let to_store = entries.clone();
        let _ =
            tokio::task::spawn_blocking(move || remember_models(&home, &program, &to_store)).await;
    }
    Ok(filter_model_rows(&entries, query))
}

impl Service {
    pub(super) async fn ask_antigravity(&self, input: Delegate) -> Result<Value, String> {
        let model = input.model.trim();
        let task = input.task.trim();
        if !crate::claude_models::valid_model(model) || task.is_empty() || task.len() > 96 * 1024 {
            return Err(
                "Supply an Antigravity model ID and a review request of up to 96 KiB.".into(),
            );
        }
        let program = executable().ok_or(
            "Install the official Antigravity CLI (agy) on this host and run agy acp --login.",
        )?;
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| "All ox workers are busy. Wait for one to finish.")?;
        let secrets = self.worker_secrets().await?;
        let task = crate::upstream::redact(task, &secrets);
        let task = crate::upstream::redact(&task, std::slice::from_ref(&self.token));
        let message = json!({"event":"user","message":{"content":task}});
        let mut args = vec![
            "--model",
            model,
            "--disable-slash-commands",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ];
        // A review of supplied excerpts cannot undo file edits or data sent by a tool.
        // Let the host owner opt into their saved tool grants for consultations.
        if std::env::var("OX_ANTIGRAVITY_REVIEW_PERMISSIONS").as_deref() != Ok("host") {
            args.extend(["--settings", r#"{"toolPermission":"strict"}"#]);
        }
        let (ok, bytes) = run(
            &program,
            &args,
            Some(format!("{message}\n")),
            consult_timeout(),
        )
        .await?;
        let answer = final_answer(ok, &bytes)
            .map_err(|e| crate::upstream::redact(&e, &secrets).into_owned())?;
        Ok(
            json!({"runtime":"antigravity","model":model,"answer":crate::upstream::redact(&answer, &secrets)}),
        )
    }
}

fn final_answer(ok: bool, bytes: &[u8]) -> Result<String, String> {
    let missing = "Antigravity returned no final result. Check agy models, host sign-in, and headless CLI support.";
    let last = bytes
        .split(|&b| b == b'\n')
        .rfind(|line| !line.is_empty())
        .ok_or(missing)?;
    let event: Value = serde_json::from_slice(last).map_err(|_| missing)?;
    if event["event"] != "result" {
        return Err(missing.into());
    }
    let result = &event["result"];
    if !ok || result["status"] != "SUCCESS" {
        return Err(format!(
            "Antigravity review failed: {}",
            result["error"]
                .as_str()
                .unwrap_or("check host sign-in and model availability")
        ));
    }
    let answer = result["response"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(missing)?;
    if answer.len() > MAX_ANSWER_BYTES {
        return Err("Antigravity answer exceeded the worker answer limit.".into());
    }
    Ok(answer.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_script(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn models_caches_on_disk_and_in_memory_and_refreshes_on_demand() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let counter = dir.path().join("count");
        let agy = dir.path().join("agy");
        write_script(
            &agy,
            &format!(
                "#!/bin/sh\necho x >> '{}'\necho 'gemini-3-pro Gemini 3 Pro'\necho 'gemini-3-flash Gemini 3 Flash'\n",
                counter.display()
            ),
        );

        let first = models(&home, &agy, "pro", false).await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["model"], "gemini-3-pro");
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );

        // Second call with different query hits in-memory cache without spawning `agy`.
        let second = models(&home, &agy, "flash", false).await.unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0]["model"], "gemini-3-flash");
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );

        // Clearing in-memory cache still hits the disk cache without spawning `agy`.
        *mem_models_cache().lock().unwrap() = None;
        let third = models(&home, &agy, "", false).await.unwrap();
        assert_eq!(third.len(), 2);
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );

        // Explicit refresh spawns `agy` again and updates the cache.
        let refreshed = models(&home, &agy, "", true).await.unwrap();
        assert_eq!(refreshed.len(), 2);
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            2
        );

        // Replacing the binary (different length) invalidates the cache.
        write_script(
            &agy,
            &format!(
                "#!/bin/sh\n# updated binary\necho x >> '{}'\necho 'gemini-4-pro Gemini 4 Pro'\n",
                counter.display()
            ),
        );
        let updated = models(&home, &agy, "", false).await.unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0]["model"], "gemini-4-pro");
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            3
        );
    }
}
