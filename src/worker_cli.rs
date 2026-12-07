//! Operator commands for the same worker inventory and launch path as the apps.
use crate::{host_lifetime::HostLink, provider::RelayError};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

pub(crate) const USAGE: &str = "\
Usage: ox worker COMMAND

  hosts [--json]                 Show hosts and named placement rules for this checkout
  start [OPTIONS] RUNTIME TASK   Start a worker from this checkout
  status JOB [--json]            Inspect a worker started with this command
  cancel JOB                     Cancel a worker started with this command

RUNTIME is codex, claude, antigravity (or agy), or opencode, optionally
followed by :MODEL (an OX API alias for codex/claude/opencode, or an account
model ID for antigravity). OpenCode requires an OX API model alias.

Options for start:
  --mode MODE                    read (default), write, classifier, yolo, or inherit
                                 Aliases: plan, workspace, accept-edits, auto, auto-review, bypass
  --host HOST                    Target host name, ID, parent, auto, or label:LABEL
  --placement RULE               Named placement rule (mutually exclusive with --host)
  --model ALIAS                  OX API model alias (alternative to RUNTIME:ALIAS)
  --subscription-model MODEL     Exact Claude or Antigravity account model ID
  --checkout PATH                Execution directory (including sibling Git worktrees)
  --max-minutes N                Wall-clock time limit in minutes (1-10080)
  --job-mode MODE                session (default), goal (codex/agy), or workflow (claude)
  --goal                         Shorthand for --job-mode goal
  --workflow                     Shorthand for --job-mode workflow
  --json                         Print the raw host reply as JSON

Quote TASK to preserve whitespace, or use -- before a task starting with a flag.

Examples:
  ox worker start --placement background codex 'Run the full test suite'
  ox worker start --mode yolo --checkout ../sibling-wt claude 'Implement the refactor'
  ox worker start --goal agy:gemini-4-neon-high 'Fix all failing tests'
  ox worker start opencode:provider/model 'Audit the API handlers'";

// Separate invocations share a private launch identity, and the host scopes
// ownership of CLI jobs to the canonical checkout.
fn launch_token() -> Result<String, RelayError> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))
        .ok_or("Set CODEX_HOME or HOME.")?;
    let path = home.join("ox-worker-cli-token");
    let read = || std::fs::read_to_string(&path);
    let token = match read() {
        Ok(token) => token,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&home)?;
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).map_err(io::Error::other)?;
            let token = hex::encode(bytes);
            let mut temporary = tempfile::NamedTempFile::new_in(&home)?;
            temporary.write_all(token.as_bytes())?;
            match temporary.persist_noclobber(&path) {
                Ok(_) => token,
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => read()?,
                Err(error) => return Err(error.error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    };
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("The OX CLI worker identity file is invalid.".into());
    }
    Ok(token)
}

async fn send_worker_hosts(socket: PathBuf, project: PathBuf) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || {
        let mut stream = UnixStream::connect(&socket).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(50)))
            .map_err(|e| e.to_string())?;
        let id = format!(
            "worker-{}",
            crate::random_token().map_err(|e| e.to_string())?
        );
        stream
            .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
            .map_err(|e| e.to_string())?;
        let frame = json!({"type":"worker_hosts","id":id,"project":project});
        let mut bytes = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        stream.write_all(&bytes).map_err(|e| e.to_string())?;
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let line = line.map_err(|_| "The session host did not answer the worker request.")?;
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match frame["type"].as_str() {
                Some("worker_reply") if frame["id"] == id.as_str() => {
                    return match frame.get("error").and_then(Value::as_str) {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
                    };
                }
                Some("error") if frame["id"].is_null() || frame["id"] == id.as_str() => {
                    return Err(frame["message"]
                        .as_str()
                        .unwrap_or("The session host refused the worker request.")
                        .into());
                }
                _ => continue,
            }
        }
        Err("The session host closed the worker request.".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_str().ok_or("Worker arguments must be UTF-8."))
        .collect::<Result<_, _>>()?;
    enum Command {
        Hosts,
        Start(Value),
        Call(Value),
    }
    let (command, json_output) = match args.as_slice() {
        [] | ["--help" | "-h"] | ["hosts" | "start" | "status" | "cancel", "--help" | "-h"] => {
            println!("{USAGE}");
            return Ok(0);
        }
        ["hosts"] | ["hosts", "--json"] => (Command::Hosts, args.len() == 2),
        ["start", rest @ ..] => {
            let (payload, json_output) = parse_start(rest)?;
            (Command::Start(payload), json_output)
        }
        [op @ ("status" | "cancel"), id, rest @ ..]
            if rest.is_empty() || (*op == "status" && rest == ["--json"]) =>
        {
            let job: u64 = id
                .parse()
                .ok()
                .filter(|id| *id > 0)
                .ok_or("Provide a worker job number.")?;
            (
                Command::Call(json!({"op":op,"job_id":job})),
                !rest.is_empty(),
            )
        }
        _ => return Err(USAGE.into()),
    };
    let project = std::env::current_dir()?.canonicalize()?;
    let socket = crate::ps::socket_path().ok_or("Could not locate the OX host socket.")?;
    let output = match command {
        Command::Hosts => send_worker_hosts(socket, project).await?,
        Command::Start(payload) => {
            let launch = launch_token()?;
            let caller = json!({
                "project": project,
                "runtime": "codex",
                "launch": launch,
                "session": null
            });
            HostLink::External { socket }
                .send(launch, caller, None, Some(payload), None)
                .await?
        }
        Command::Call(call) => {
            let launch = launch_token()?;
            let caller = json!({
                "project": project,
                "runtime": "codex",
                "launch": launch,
                "session": null
            });
            HostLink::External { socket }
                .send(launch, caller, None, None, Some(call))
                .await?
        }
    };
    if json_output {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else if args[0] == "hosts" {
        print_hosts(&output);
    } else {
        print_job(&output);
    }
    Ok(0)
}

fn parse_mode(raw: &str) -> Result<&'static str, RelayError> {
    let normalized = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match normalized.as_str() {
        "inherit" => Ok("inherit"),
        "read" | "read_only" | "readonly" | "plan" | "default" => Ok("read"),
        "write" | "workspace" | "workspace_write" | "accept_edits" => Ok("write"),
        "classifier" | "auto_review" | "auto" => Ok("classifier"),
        "yolo" | "bypass" | "bypass_permissions" => Ok("yolo"),
        _ => Err(
            "Choose --mode read, write, classifier, yolo, or inherit (aliases: plan, workspace, accept-edits, auto, auto-review, bypass)."
                .into(),
        ),
    }
}

fn parse_job_mode(raw: &str) -> Result<&'static str, RelayError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "session" => Ok("session"),
        "goal" => Ok("goal"),
        "workflow" => Ok("workflow"),
        _ => Err("Choose --job-mode session, goal, or workflow.".into()),
    }
}

fn normalize_runtime(raw: &str) -> Option<&'static str> {
    match raw {
        "codex" => Some("codex"),
        "claude" => Some("claude"),
        "antigravity" | "agy" => Some("antigravity"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

#[derive(Default)]
struct StartOptions<'a> {
    host: Option<&'a str>,
    placement: Option<&'a str>,
    permission: Option<&'static str>,
    model: Option<&'a str>,
    subscription_model: Option<&'a str>,
    checkout: Option<&'a str>,
    max_minutes: Option<u32>,
    job_mode: Option<&'static str>,
    json_output: bool,
}

impl<'a> StartOptions<'a> {
    fn parse_leading(&mut self, mut args: &'a [&'a str]) -> Result<&'a [&'a str], RelayError> {
        while let Some(&flag) = args.first() {
            if flag == "--" || !flag.starts_with('-') {
                break;
            }
            args = &args[1..];
            match flag {
                "--goal" => {
                    if self.job_mode.replace("goal").is_some() {
                        return Err(
                            "Choose one job mode (--job-mode, --goal, or --workflow).".into()
                        );
                    }
                }
                "--workflow" => {
                    if self.job_mode.replace("workflow").is_some() {
                        return Err(
                            "Choose one job mode (--job-mode, --goal, or --workflow).".into()
                        );
                    }
                }
                "--json" => self.json_output = true,
                "--host"
                | "--placement"
                | "--mode"
                | "--model"
                | "--subscription-model"
                | "--checkout"
                | "--max-minutes"
                | "--job-mode" => {
                    let Some(&value) = args.first() else {
                        return Err(format!("Provide a value for {flag}.").into());
                    };
                    args = &args[1..];
                    match flag {
                        "--host" if self.host.is_none() => self.host = Some(value),
                        "--placement" if self.placement.is_none() => self.placement = Some(value),
                        "--mode" if self.permission.is_none() => {
                            self.permission = Some(parse_mode(value)?);
                        }
                        "--model" if self.model.is_none() => self.model = Some(value),
                        "--subscription-model" if self.subscription_model.is_none() => {
                            self.subscription_model = Some(value);
                        }
                        "--checkout" if self.checkout.is_none() => {
                            if value.trim().is_empty() {
                                return Err("Provide a worker checkout directory.".into());
                            }
                            self.checkout = Some(value);
                        }
                        "--max-minutes" if self.max_minutes.is_none() => {
                            let minutes: u32 = value
                                .parse()
                                .ok()
                                .filter(|&m| (1..=7 * 24 * 60).contains(&m))
                                .ok_or("max-minutes must be between 1 and 10080.")?;
                            self.max_minutes = Some(minutes);
                        }
                        "--job-mode" if self.job_mode.is_none() => {
                            self.job_mode = Some(parse_job_mode(value)?);
                        }
                        "--job-mode" => {
                            return Err(
                                "Choose one job mode (--job-mode, --goal, or --workflow).".into()
                            );
                        }
                        _ => return Err(format!("Provide {flag} once.").into()),
                    }
                }
                _ => {
                    return Err(format!(
                        "Unknown option {flag:?}. Use -- before a task starting with a flag."
                    )
                    .into());
                }
            }
        }
        Ok(args)
    }
}

#[cfg(test)]
fn start(args: &[&str]) -> Result<Value, RelayError> {
    parse_start(args).map(|(payload, _)| payload)
}

fn parse_start(args: &[&str]) -> Result<(Value, bool), RelayError> {
    let mut opts = StartOptions::default();
    let args = opts.parse_leading(args)?;
    let [route, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let rest = opts.parse_leading(rest)?;
    if opts.host.is_some() && opts.placement.is_some() {
        return Err("Choose --host or --placement.".into());
    }
    let (raw_runtime, suffix) = match route.split_once(':') {
        Some((_, "")) => return Err("Provide a model after ':'.".into()),
        Some((runtime, model)) => (runtime, Some(model)),
        None => (*route, None),
    };
    let Some(runtime) = normalize_runtime(raw_runtime) else {
        return Err(USAGE.into());
    };
    let (model, subscription_model) = if runtime == "antigravity" {
        if opts.model.is_some() {
            return Err(
                "Antigravity uses your Google account. Use --subscription-model or antigravity:MODEL instead of --model."
                    .into(),
            );
        }
        let pinned = match (suffix, opts.subscription_model) {
            (Some(_), Some(_)) => {
                return Err(
                    "Provide an Antigravity model either as antigravity:MODEL or --subscription-model, not both."
                        .into(),
                );
            }
            (Some(m), None) | (None, Some(m)) => Some(m),
            (None, None) => None,
        };
        (None, pinned)
    } else {
        let model = match (suffix, opts.model) {
            (Some(_), Some(_)) => {
                return Err(
                    "Provide an API model either as RUNTIME:MODEL or --model, not both.".into(),
                );
            }
            (Some(m), None) | (None, Some(m)) => Some(m),
            (None, None) => None,
        };
        (model, opts.subscription_model)
    };
    if runtime == "opencode" && model.is_none() {
        return Err(
            "OpenCode runs on OX API models and has no subscription route. Use opencode:ALIAS or --model ALIAS."
                .into(),
        );
    }
    if let Some(alias) = model
        && (alias.trim().is_empty() || alias.len() > 256 || alias.starts_with('-'))
    {
        return Err("Provide an ox model alias of up to 256 bytes.".into());
    }
    if let Some(pinned) = subscription_model {
        if !matches!(runtime, "claude" | "antigravity") {
            return Err("--subscription-model pins a Claude or Antigravity account model.".into());
        }
        if model.is_some() {
            return Err(
                "Choose either --model (OX API alias) or --subscription-model (account model), not both."
                    .into(),
            );
        }
        if !crate::claude_models::valid_model(pinned) {
            return Err(
                "Provide an account model ID such as claude-fable-5-2 or gemini-4-neon-high."
                    .into(),
            );
        }
    }
    let task = rest.strip_prefix(&["--"]).unwrap_or(rest).join(" ");
    if task.trim().is_empty() || task.len() > 32 * 1024 {
        return Err("Provide a task of up to 32 KiB.".into());
    }
    let job_mode = opts.job_mode.unwrap_or("session");
    if job_mode == "goal"
        && (!matches!(runtime, "codex" | "antigravity") || task.chars().count() > 4000)
    {
        return Err(
            "Goal mode requires Codex or Antigravity and an objective of at most 4,000 characters."
                .into(),
        );
    }
    if job_mode == "workflow" && runtime != "claude" {
        return Err("Workflow mode requires Claude Code.".into());
    }
    let permission = opts.permission.unwrap_or("read");
    let host = if opts.placement.is_none() && opts.host.is_none() {
        Some("parent")
    } else {
        opts.host
    };
    let mut payload = json!({
        "parent": "ox worker",
        "runtime": runtime,
        "model": model,
        "mode": job_mode,
        "task": task,
        "permission": permission,
        "host": host,
        "placement": opts.placement,
    });
    if permission == "yolo" {
        payload["yolo_confirmed"] = json!(true);
    }
    if let Some(checkout) = opts.checkout {
        payload["checkout"] = json!(checkout);
    }
    if let Some(pinned) = subscription_model {
        payload["subscription_model"] = json!(pinned);
    }
    if let Some(minutes) = opts.max_minutes {
        payload["max_minutes"] = json!(minutes);
    }
    Ok((payload, opts.json_output))
}

fn printable(raw: Option<&str>, missing: &str) -> String {
    raw.unwrap_or(missing)
        .chars()
        .filter(|ch| !ch.is_control())
        .collect()
}

fn print_hosts(output: &Value) {
    println!("Hosts");
    for row in output["hosts"].as_array().into_iter().flatten() {
        let name = printable(
            row["paired_name"]
                .as_str()
                .or_else(|| row["host"]["name"].as_str()),
            "Unknown host",
        );
        let status = if row["parent_host"] == true {
            "current host".into()
        } else if row["status"] == "online" && row["has_project"] == false {
            "checkout needed".into()
        } else {
            printable(row["status"].as_str(), "unknown").replace('_', " ")
        };
        println!("  {name} · {status}");
    }
    if let Some(rules) = output["named_placements"]
        .as_object()
        .filter(|rules| !rules.is_empty())
    {
        println!("\nPlacement rules");
        for (rule, selector) in rules {
            let suffix = if output["background_placement"] == rule.as_str() {
                " · background preference"
            } else {
                ""
            };
            println!(
                "  {} → {}{}",
                printable(Some(rule), ""),
                printable(selector.as_str(), ""),
                suffix
            );
        }
    }
    for key in ["warning", "placement_error", "project_rules_error"] {
        if let Some(message) = output[key].as_str() {
            println!("\n{}", printable(Some(message), ""));
        }
    }
    println!("\nStart with ox worker start --help");
}

fn print_job(output: &Value) {
    let status = printable(output["status"].as_str(), "accepted").replace('_', " ");
    let host = output["worker_host"]["name"]
        .as_str()
        .map(|name| format!(" on {}", printable(Some(name), "")))
        .unwrap_or_default();
    if let Some(id) = output["job_id"].as_u64() {
        println!("Worker {id}{host} · {status}");
        println!("Inspect with ox worker status {id}");
    } else {
        println!("{status}");
    }
    for key in ["message", "error", "worker_changes_error"] {
        if let Some(message) = output[key].as_str() {
            println!("{}", printable(Some(message), ""));
        }
    }
    if let Some(reference) = output["worker_changes"]["reference"].as_str() {
        println!("Result ref  {}", printable(Some(reference), ""));
    }
    if let Some(checkout) = output["worker_changes"]["checkout"].as_str() {
        println!("Checkout    {}", printable(Some(checkout), ""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_stay_local_unless_the_operator_selects_a_destination() {
        let local = start(&["codex", "read files"]).unwrap();
        assert_eq!(local["host"], "parent");
        assert_eq!(local["permission"], "read");
        assert_eq!(local["mode"], "session");
        assert!(local.get("yolo_confirmed").is_none());
        let background = start(&[
            "--placement",
            "background",
            "--mode",
            "write",
            "claude:provider/model",
            "run tests",
        ])
        .unwrap();
        assert!(background["host"].is_null());
        assert_eq!(background["placement"], "background");
        assert_eq!(background["permission"], "write");
        assert_eq!(background["model"], "provider/model");
        assert!(
            start(&[
                "--host",
                "build",
                "--placement",
                "background",
                "codex",
                "run tests"
            ])
            .is_err()
        );
    }

    #[test]
    fn supports_all_four_runtimes_and_model_flags() {
        let agy = start(&["agy:gemini-4-neon-high", "--goal", "ship feature"]).unwrap();
        assert_eq!(agy["runtime"], "antigravity");
        assert!(agy["model"].is_null());
        assert_eq!(agy["subscription_model"], "gemini-4-neon-high");
        assert_eq!(agy["mode"], "goal");

        let agy_flag = start(&[
            "--subscription-model",
            "gemini-4-neon",
            "antigravity",
            "audit",
        ])
        .unwrap();
        assert_eq!(agy_flag["runtime"], "antigravity");
        assert_eq!(agy_flag["subscription_model"], "gemini-4-neon");

        let claude_sub = start(&[
            "claude",
            "--subscription-model",
            "claude-fable-5-2",
            "--workflow",
            "migrate",
        ])
        .unwrap();
        assert_eq!(claude_sub["runtime"], "claude");
        assert!(claude_sub["model"].is_null());
        assert_eq!(claude_sub["subscription_model"], "claude-fable-5-2");
        assert_eq!(claude_sub["mode"], "workflow");

        let opencode = start(&["opencode:openrouter/fast", "check tests"]).unwrap();
        assert_eq!(opencode["runtime"], "opencode");
        assert_eq!(opencode["model"], "openrouter/fast");

        let opencode_flag =
            start(&["--model", "openrouter/fast", "opencode", "check tests"]).unwrap();
        assert_eq!(opencode_flag["runtime"], "opencode");
        assert_eq!(opencode_flag["model"], "openrouter/fast");

        // OpenCode requires an API model; Antigravity rejects --model.
        assert!(start(&["opencode", "check tests"]).is_err());
        assert!(start(&["--model", "openrouter/fast", "agy", "audit"]).is_err());
        assert!(
            start(&[
                "--model",
                "provider/a",
                "--subscription-model",
                "claude-fable-5-2",
                "claude",
                "audit"
            ])
            .is_err()
        );
    }

    #[test]
    fn supports_all_permission_modes_aliases_and_worker_options() {
        for (input, expected) in [
            ("read", "read"),
            ("plan", "read"),
            ("write", "write"),
            ("workspace", "write"),
            ("accept-edits", "write"),
            ("classifier", "classifier"),
            ("auto", "classifier"),
            ("auto-review", "classifier"),
            ("yolo", "yolo"),
            ("bypass", "yolo"),
            ("inherit", "inherit"),
        ] {
            let payload = start(&["--mode", input, "codex", "do work"]).unwrap();
            assert_eq!(payload["permission"], expected, "mode {input}");
            assert_eq!(payload["yolo_confirmed"] == true, expected == "yolo");
        }
        assert!(start(&["--mode", "invalid", "codex", "do work"]).is_err());
        assert!(start(&["--mode", "", "codex", "do work"]).is_err());

        let full = start(&[
            "--mode",
            "bypass",
            "--checkout",
            "../sibling-wt",
            "--max-minutes",
            "90",
            "--job-mode",
            "goal",
            "codex",
            "--",
            "--flag-like-task",
        ])
        .unwrap();
        assert_eq!(full["permission"], "yolo");
        assert_eq!(full["yolo_confirmed"], true);
        assert_eq!(full["checkout"], "../sibling-wt");
        assert_eq!(full["max_minutes"], 90);
        assert_eq!(full["mode"], "goal");
        assert_eq!(full["task"], "--flag-like-task");

        // Invalid job modes and bounds are rejected.
        assert!(start(&["--goal", "claude", "not supported"]).is_err());
        assert!(start(&["--workflow", "codex", "not supported"]).is_err());
        assert!(start(&["--max-minutes", "0", "codex", "work"]).is_err());
        assert!(start(&["--max-minutes", "10081", "codex", "work"]).is_err());
    }
}
