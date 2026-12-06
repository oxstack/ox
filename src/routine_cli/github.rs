//! A sandboxed HTTP listener talks to a workspace-specific broker over stdio.

mod listener;
mod sandbox;

use crate::provider::RelayError;
use serde_json::{Value, json};
use std::{io::Read, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_BODY: usize = 1024 * 1024;
const MAX_FRAME: u64 = (MAX_BODY * 6 + 4096) as u64;

pub(super) async fn run(command: &[&str]) -> Result<u8, RelayError> {
    match command {
        ["configure", project, repository] => {
            let mut secret = String::new();
            std::io::stdin()
                .take(crate::ps::MAX_FRAME)
                .read_to_string(&mut secret)?;
            if secret.len() as u64 == crate::ps::MAX_FRAME {
                return Err("Webhook configuration exceeds the OX host frame size.".into());
            }
            host(json!({
                "action": "configure", "project": project, "repository": repository,
                "secret": secret.trim_end_matches(['\r', '\n'])
            }))?;
            println!("Configured GitHub webhook for {repository}.");
        }
        ["disable", project] => {
            host(json!({"action": "disable", "project": project}))?;
            println!("Disabled the workspace's GitHub webhook.");
        }
        ["serve", project, port] | ["serve", project, port, "--no-sandbox"] => {
            return serve(project, port.parse()?, command.len() == 3).await;
        }
        // The private child has no workspace, host address or signing key.
        ["__listener", port] => return listener::run(port.parse()?).await,
        _ => return Err(
            "Usage: ox routine github-webhook configure PROJECT OWNER/REPO | disable PROJECT | serve PROJECT PORT [--no-sandbox]".into(),
        ),
    }
    Ok(0)
}

fn host(request: Value) -> Result<(), RelayError> {
    let mut connection =
        crate::ps::Host::connect_for_routines()?.ok_or("OX host is not running.")?;
    if !connection.supports_github_webhooks() {
        return Err("Update the OX host to configure and verify GitHub webhooks.".into());
    }
    let response = connection.routine(None, json!({"op": "github_webhook", "request": request}))?;
    if let Some(error) = response["error"].as_str() {
        return Err(error.to_owned().into());
    }
    Ok(())
}

async fn serve(project: &str, port: u16, isolated: bool) -> Result<u8, RelayError> {
    if crate::ps::Host::connect_for_routines()?.is_none_or(|host| !host.supports_github_webhooks())
    {
        return Err("Update and start the OX host before starting the webhook receiver.".into());
    }
    let mut child = sandbox::command(port, isolated)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("Could not start the webhook sandbox: {error}"))?;
    let mut response = child.stdin.take().expect("piped stdin");
    let mut incoming = BufReader::new(child.stdout.take().expect("piped stdout"));
    loop {
        use tokio::io::AsyncReadExt;
        let mut line = Vec::new();
        let len = (&mut incoming)
            .take(MAX_FRAME)
            .read_until(b'\n', &mut line)
            .await?;
        if len == 0 {
            let status = child.wait().await?;
            return Err(format!("The webhook listener exited ({status}).").into());
        }
        if len as u64 == MAX_FRAME {
            return Err("The webhook sandbox exceeded its message size.".into());
        }
        let delivery: Value = serde_json::from_slice(&line)?;
        let project = project.to_owned();
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            tokio::task::spawn_blocking(move || {
                host(json!({"action": "delivery", "project": project, "delivery": delivery}))
            }),
        )
        .await;
        let status = match result {
            Ok(Ok(Ok(()))) => 202,
            Ok(Ok(Err(error))) => match error.to_string().as_str() {
                "Invalid GitHub signature." => 401,
                "The GitHub delivery is for another repository."
                | "GitHub webhooks are disabled for this workspace."
                | "The webhook's workspace is no longer registered."
                | "The webhook repository does not match the registered workspace repository." => {
                    403
                }
                "Invalid GitHub delivery JSON." | "Invalid GitHub delivery ID." => 400,
                _ => {
                    eprintln!("Could not publish a GitHub webhook: {error}");
                    503
                }
            },
            _ => 503,
        };
        response.write_all(format!("{status}\n").as_bytes()).await?;
    }
}
