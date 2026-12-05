//! Operator commands for the same worker inventory and launch path as the apps.
use crate::{host_lifetime::HostLink, provider::RelayError};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

pub(crate) const USAGE: &str = "\
Usage: ox worker COMMAND

  hosts [--json]                 Show hosts and named placement rules for this checkout
  start [OPTIONS] RUNTIME TASK   Start a worker from this checkout
  status JOB [--json]            Inspect a worker started with this command
  cancel JOB                     Cancel a worker started with this command

RUNTIME is codex or claude, optionally followed by :provider/model.
Use --placement RULE or --host HOST to select a destination. The default is
the current host. Use --mode read or --mode write to set access (default read).
Quote TASK to preserve whitespace, or use -- before a task starting with a flag.

Example: ox worker start --placement background codex 'Run the full test suite'";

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

pub(crate) async fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_str().ok_or("Worker arguments must be UTF-8."))
        .collect::<Result<_, _>>()?;
    let (start, call, json_output) = match args.as_slice() {
        [] | ["--help" | "-h"] | ["start", "--help" | "-h"] => {
            println!("{USAGE}");
            return Ok(0);
        }
        ["hosts"] | ["hosts", "--json"] => {
            (None, Some(json!({"op":"list_hosts"})), args.len() == 2)
        }
        ["start", rest @ ..] => (Some(start(rest)?), None, false),
        [op @ ("status" | "cancel"), id, rest @ ..]
            if rest.is_empty() || (*op == "status" && rest == ["--json"]) =>
        {
            let job: u64 = id
                .parse()
                .ok()
                .filter(|id| *id > 0)
                .ok_or("Provide a worker job number.")?;
            (None, Some(json!({"op":op,"job_id":job})), !rest.is_empty())
        }
        _ => return Err(USAGE.into()),
    };
    let project = std::env::current_dir()?.canonicalize()?;
    let socket = crate::ps::socket_path().ok_or("Could not locate the OX host socket.")?;
    let launch = launch_token()?;
    let caller = json!({"project":project,"runtime":"codex","launch":launch,"session":null});
    let output = HostLink::External { socket }
        .send(launch, caller, None, start, call)
        .await?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else if args[0] == "hosts" {
        print_hosts(&output);
    } else {
        print_job(&output);
    }
    Ok(0)
}

fn start(mut args: &[&str]) -> Result<Value, RelayError> {
    let (mut host, mut placement, mut permission) = (None, None, "read");
    while let [
        flag @ ("--host" | "--placement" | "--mode"),
        value,
        rest @ ..,
    ] = args
    {
        match *flag {
            "--host" if host.is_none() => host = Some(*value),
            "--placement" if placement.is_none() => placement = Some(*value),
            "--mode" if matches!(*value, "read" | "write") => permission = value,
            "--mode" => return Err("Choose --mode read or --mode write.".into()),
            _ => return Err(format!("Provide {flag} once.").into()),
        }
        args = rest;
    }
    if host.is_some() && placement.is_some() {
        return Err("Choose --host or --placement.".into());
    }
    let [route, task @ ..] = args else {
        return Err(USAGE.into());
    };
    let (runtime, model) = route
        .split_once(':')
        .map_or((*route, None), |(runtime, model)| (runtime, Some(model)));
    let task = task.strip_prefix(&["--"]).unwrap_or(task).join(" ");
    if !matches!(runtime, "codex" | "claude") || model == Some("") || task.trim().is_empty() {
        return Err(USAGE.into());
    }
    if placement.is_none() && host.is_none() {
        host = Some("parent");
    }
    Ok(json!({
        "parent":"ox worker", "runtime":runtime, "model":model, "mode":"session", "task":task,
        "permission":permission, "host":host, "placement":placement
    }))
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
}
