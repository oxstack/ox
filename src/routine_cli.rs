//! Terminal and MCP request construction for routines owned by an OX host.

use crate::provider::RelayError;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Read};

mod github;

const USAGE: &str = "Usage: ox routine [--host HOST] [--json] COMMAND

  list [--project ID]          List routines, optionally in a registered project
  inspect ID                  Show the saved definition and run history
  create                      Save a new definition from a JSON or TOML on stdin
  edit                        Save a changed definition from a JSON or TOML on stdin
  pause ID REVISION           Pause future triggers
  resume ID REVISION          Enable future triggers
  archive ID REVISION         Archive a routine
  run ID                      Queue a run and return its ID
  status ID [RUN]             Show runs for a routine, or one specific run
  cancel RUN                  Cancel a run
  recover RUN                 Continue from a checkpoint on the backup route
  preview                     Preview a calendar schedule from JSON on stdin
  emit                        Publish a structured event from JSON on stdin
  github-webhook configure PROJECT OWNER/REPO
                              Bind a repository and read its secret from stdin
  github-webhook serve PROJECT PORT [--no-sandbox]
                              Receive workspace webhook events in an OS sandbox
  github-webhook disable PROJECT
                              Revoke the workspace's GitHub webhook

Reuse the definition returned by inspect for an edit. Keep its current revision
so the host can detect concurrent changes. Review any outstanding actions
before using recover. The local OX host owns routines by default. Use --host
with the ID or name of a paired owner.

Use --json for the full host response, including the current definition when an
edit conflicts. Create and edit accept JSON or TOML with [[steps]]. Preview and emit take JSON.";

fn parse_toml_definition(input: &str) -> Result<Value, RelayError> {
    fn convert(value: &toml_edit::Value) -> Value {
        use toml_edit::Value as T;
        match value {
            T::String(s) => json!(s.value()),
            T::Integer(n) => json!(n.value()),
            T::Float(n) => json!(n.value()),
            T::Boolean(b) => json!(b.value()),
            T::Datetime(d) => json!(d.value().to_string()),
            T::Array(a) => Value::Array(a.iter().map(convert).collect()),
            T::InlineTable(t) => Value::Object(
                t.iter()
                    .map(|(key, v)| (key.to_owned(), convert(v)))
                    .collect(),
            ),
        }
    }
    let doc = input.parse::<toml_edit::DocumentMut>()?;
    Ok(convert(&toml_edit::Value::InlineTable(
        doc.into_table().into_inline_table(),
    )))
}
#[test]
fn declarative_steps_are_sent_as_an_ordered_array() {
    let v = parse_toml_definition(
        r#"
 title="Release"
 [primary.route]
 runtime="codex"
 [[steps]]
 name="build"
 [[steps]]
 name="review"
 after=["build"]
 "#,
    )
    .unwrap();
    assert_eq!(v["steps"][1]["after"][0], "build");
    assert_eq!(v["primary"]["route"]["runtime"], "codex");
}
pub(crate) fn print_usage() {
    println!("{USAGE}");
}

pub(crate) async fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or("Routine arguments must be UTF-8."))
        .collect::<Result<Vec<_>, _>>()?;
    let mut args = args.into_iter();
    let mut host = None;
    let mut json_output = false;
    let mut command = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            "help" | "--help" | "-h" => {
                print_usage();
                return Ok(0);
            }
            "--json" => json_output = true,
            "--host" if host.is_none() => {
                host = Some(
                    args.next()
                        .filter(|a| !a.starts_with('-'))
                        .ok_or("Provide an owner after --host.")?
                        .to_owned(),
                );
            }
            other => command.push(other),
        }
    }
    if command.is_empty() {
        print_usage();
        return Ok(0);
    }
    if command[0] == "github-webhook" {
        if host.is_some() {
            return Err("Run the GitHub webhook receiver on the routine owner.".into());
        }
        return github::run(&command[1..]).await;
    }
    let json_input = matches!(command.as_slice(), ["create" | "edit" | "emit" | "preview"]);
    let input = if json_input {
        let mut input = Vec::new();
        io::stdin()
            .lock()
            .take(crate::ps::MAX_FRAME)
            .read_to_end(&mut input)?;
        if input.len() as u64 == crate::ps::MAX_FRAME {
            return Err("Routine input exceeds the OX host frame size.".into());
        }
        Some(
            if matches!(command.as_slice(), ["create" | "edit"])
                && input.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
            {
                parse_toml_definition(std::str::from_utf8(&input)?)?
            } else {
                serde_json::from_slice(&input)?
            },
        )
    } else {
        None
    };
    let (request, follow_up) = request(&command, input)?;
    let response = tokio::task::spawn_blocking(move || {
        let mut connection =
            crate::ps::Host::connect()?.ok_or("OX host is not running. Run `ox host install`.")?;
        let response = connection.routine(host.as_deref(), request)?;
        follow_up.apply(response, |request| {
            connection.routine(host.as_deref(), request)
        })
    })
    .await??;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(u8::from(response["error"].is_string()));
    }
    if let Some(error) = response["error"].as_str() {
        return Err(error.to_owned().into());
    }
    match command[0] {
        "list" => print_summary(&response, true),
        "run" | "pause" | "resume" | "archive" | "cancel" | "recover" => {
            print_summary(&response, false)
        }
        _ => println!("{}", serde_json::to_string_pretty(&response)?),
    }
    Ok(0)
}

#[derive(Debug, PartialEq)]
enum FollowUp {
    None,
    SelectRun { run: Option<String> },
    ChangeState { revision: u64, state: &'static str },
}

impl FollowUp {
    fn apply(
        self,
        mut response: Value,
        mut send: impl FnMut(Value) -> Result<Value, RelayError>,
    ) -> Result<Value, RelayError> {
        if response["error"].is_string() {
            return Ok(response);
        }
        match self {
            Self::None => Ok(response),
            Self::SelectRun { run } => {
                let runs = response["runs"]
                    .as_array_mut()
                    .ok_or("The host returned invalid run history.")?;
                if let Some(run) = run {
                    runs.retain(|entry| entry["id"] == run.as_str());
                    if runs.is_empty() {
                        response["error"] = json!("The routine has no run with that ID.");
                    }
                }
                response["definitions"] = json!([]);
                Ok(response)
            }
            Self::ChangeState { revision, state } => {
                let Some(mut definition) = response["definitions"].get(0).cloned() else {
                    return Err("The host did not return the routine definition.".into());
                };
                if definition["revision"].as_u64() != Some(revision) {
                    response["error"] = json!(
                        "This routine changed. Inspect the current definition and retry with its revision."
                    );
                    return Ok(response);
                }
                definition["enabled"] = json!(state == "resume");
                if state == "archive" {
                    definition["archived"] = json!(true);
                }
                send(json!({"op":"save","definition":definition}))
            }
        }
    }
}

fn request(command: &[&str], input: Option<Value>) -> Result<(Value, FollowUp), RelayError> {
    let mut follow_up = FollowUp::None;
    let request = match command {
        ["list"] => json!({"op":"list"}),
        ["list", "--project", project] => json!({"op":"list","project":project}),
        ["inspect" | "get", routine] => json!({"op":"get","routine":routine}),
        ["run", routine] => json!({"op":"run","routine":routine}),
        ["cancel", run] => json!({"op":"cancel","run":run}),
        ["recover", run] => json!({"op":"recover","run":run}),
        ["status", routine, rest @ ..] if rest.len() <= 1 => {
            follow_up = FollowUp::SelectRun {
                run: rest.first().map(|value| (*value).to_owned()),
            };
            json!({"op":"get","routine":routine})
        }
        [state @ ("pause" | "resume" | "archive"), routine, revision] => {
            let revision = revision
                .parse()
                .map_err(|_| "Revision must be an unsigned integer.")?;
            follow_up = FollowUp::ChangeState {
                revision,
                state: match *state {
                    "pause" => "pause",
                    "resume" => "resume",
                    _ => "archive",
                },
            };
            json!({"op":"get","routine":routine})
        }
        ["create" | "edit" | "emit" | "preview"] => {
            let input = input
                .filter(Value::is_object)
                .ok_or("Provide one JSON object on stdin.")?;
            match command[0] {
                "emit" => json!({"op":"emit","event":input}),
                "preview" => json!({"op":"preview","schedule":input}),
                "create" => {
                    if input.get("revision").is_some_and(|r| r.as_u64() != Some(0))
                        || input.get("id").is_some_and(|id| id.as_str() != Some(""))
                    {
                        return Err(
                            "Create accepts a new definition. Use edit for an existing routine."
                                .into(),
                        );
                    }
                    json!({"op":"save","definition":input})
                }
                _ => json!({"op":"save","definition":input}),
            }
        }
        _ => return Err(USAGE.into()),
    };
    Ok((request, follow_up))
}

fn print_summary(response: &Value, overview: bool) {
    let definitions = response["definitions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let runs = response["runs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if definitions.is_empty() && runs.is_empty() {
        println!("No routines on this host.");
    }
    for definition in definitions {
        let state = if definition["archived"] == true {
            "archived"
        } else if definition["enabled"] == true {
            "enabled"
        } else {
            "paused"
        };
        let id = definition["id"].as_str().unwrap_or_default();
        let title = definition["title"].as_str().unwrap_or_default();
        let revision = &definition["revision"];
        println!("{id}  {title}  ({state}, revision {revision})");
        if overview {
            if definition["checkout"].as_str() == Some("worktree") {
                println!("  Checkout worktree per run");
            }
            if let Some(gate) = definition["gate_command"]
                .as_str()
                .filter(|g| !g.trim().is_empty())
            {
                println!("  Gate {gate}");
            }
            if let Some(next) = response["next_by_routine"][id]
                .as_i64()
                .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
            {
                println!("  Next {}", next.format("%Y-%m-%d %H:%M UTC"));
            }
            if let (Some(source), Some(event)) = (
                definition["event"]["source"].as_str(),
                definition["event"]["name"].as_str(),
            ) {
                println!("  Event {source} / {event}");
            }
            if let Some(status) = runs
                .iter()
                .find(|run| run["routine"] == id)
                .and_then(|run| run["status"].as_str())
            {
                println!("  Latest run {status}");
            }
        }
    }
    for run in runs.iter().filter(|_| !overview) {
        let gate_code = run["gate_exit_code"]
            .as_i64()
            .map_or_else(String::new, |code| format!("  gate exit {code}"));
        println!(
            "{}  {}{}{}",
            run["id"].as_str().unwrap_or_default(),
            run["status"].as_str().unwrap_or_default(),
            gate_code,
            run["thread"]
                .as_str()
                .map_or_else(String::new, |thread| format!("  thread {thread}"))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_pause_preserves_current_definition_without_saving() {
        let (_, follow_up) = request(&["pause", "routine", "3"], None).unwrap();
        let current = json!({"definitions":[{"revision":4, "enabled":true}]});
        let response = follow_up
            .apply(current, |_| panic!("stale revision was saved"))
            .unwrap();
        assert_eq!(response["definitions"][0]["revision"], 4);
        assert!(response["error"].is_string());
    }

    #[test]
    fn archive_sends_the_host_definition_and_its_current_revision() {
        let (_, follow_up) = request(&["archive", "routine", "3"], None).unwrap();
        let original =
            json!({"id":"routine", "revision":3, "enabled":true, "instructions":"Read the notes."});
        follow_up
            .apply(json!({"definitions":[original]}), |request| {
                assert_eq!(request["op"], "save");
                assert_eq!(request["definition"]["revision"], 3);
                assert_eq!(request["definition"]["instructions"], "Read the notes.");
                assert_eq!(request["definition"]["archived"], true);
                assert_eq!(request["definition"]["enabled"], false);
                Ok(json!({}))
            })
            .unwrap();
    }
}
