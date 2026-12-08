//! One-turn design consultations through the official, signed-in Antigravity CLI.
use super::{
    Delegate, MAX_ANSWER_BYTES, MAX_REPLY_BYTES, Service, consult_timeout, jobs::WorkerProcess,
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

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
        let status = process.child.wait().await.map_err(|e| e.to_string())?;
        Ok((status.success(), bytes))
    })
    .await
    .map_err(|_| "Antigravity timed out.".to_owned())?
}

pub(super) async fn models(program: &Path, query: &str) -> Result<Vec<Value>, String> {
    let (ok, bytes) = run(program, &["models"], None, Duration::from_secs(10)).await?;
    if !ok || bytes.is_empty() {
        return Err("Antigravity could not list models. Run agy models on the host and sign in with agy acp --login if prompted.".into());
    }
    let mut rows = Vec::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let Some((id, display)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let display = display.trim();
        let searchable = format!("antigravity google {id} {display}").to_lowercase();
        if crate::claude_models::valid_model(id)
            && !display.is_empty()
            && query
                .split_whitespace()
                .all(|word| searchable.contains(word))
        {
            rows.push(json!({
                "model": id, "display_name": display, "runtime": "antigravity",
                "billing": "Antigravity account", "tools": ["ask_ox_antigravity", "start_ox_worker"],
                "tool": "ask_ox_antigravity",
            }));
        }
    }
    Ok(rows)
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
