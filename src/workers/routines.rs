use serde_json::{Value, json};

use super::Service;

struct Tool {
    name: &'static str,
    op: &'static str,
    description: &'static str,
    required: &'static [&'static str],
    properties: fn() -> Value,
    read_only: bool,
}

const TOOLS: [Tool; 7] = [
    Tool {
        name: "list_ox_routines",
        op: "list",
        description: "Find the OX routines available to this project, including any gate_command and gate_timeout_seconds. Pass host to find routines on a linked owner.",
        required: &[],
        properties: || json!({"project":{"type":"string","description":"Optional registered project ID."}}),
        read_only: true,
    },
    Tool {
        name: "get_ox_routine",
        op: "get",
        description: "Read an OX routine's definition (including gate_command and gate_timeout_seconds), current revision, schedule, and run history with thread links.",
        required: &["routine"],
        properties: || json!({"routine":{"type":"string","description":"Routine ID."}}),
        read_only: true,
    },
    Tool {
        name: "save_ox_routine",
        op: "save",
        description: "Save instructions and triggers on the OX host. Omit ID and revision to create. For an edit, use the definition and current revision from get_ox_routine. Set enabled to false to pause, true to resume, or set archived to true to archive. The host returns the current definition if the revision changed.",
        required: &["definition"],
        properties: definition_schema,
        read_only: false,
    },
    Tool {
        name: "run_ox_routine",
        op: "run",
        description: "Queue one manual occurrence of a saved OX routine. Inspect it with get_ox_routine to find the thread and run status.",
        required: &["routine"],
        properties: || json!({"routine":{"type":"string","description":"Routine ID."}}),
        read_only: false,
    },
    Tool {
        name: "cancel_ox_routine_run",
        op: "cancel",
        description: "Cancel the specific OX routine run with this ID.",
        required: &["run"],
        properties: || json!({"run":{"type":"string","description":"Run ID from get_ox_routine."}}),
        read_only: false,
    },
    Tool {
        name: "recover_ox_routine_run",
        op: "recover",
        description: "Continue an interrupted run on its configured backup from a confirmed checkpoint. Inspect the run and its outstanding actions first. Calling this tool confirms that it is safe to continue from that checkpoint.",
        required: &["run"],
        properties: || json!({"run":{"type":"string","description":"Interrupted run ID from get_ox_routine."}}),
        read_only: false,
    },
    Tool {
        name: "preview_ox_routine_schedule",
        op: "preview",
        description: "Preview the next calendar trigger times as Unix seconds in UTC before saving a routine.",
        required: &["schedule"],
        properties: || json!({"schedule":schedule_schema()}),
        read_only: true,
    },
];

fn schedule_schema() -> Value {
    json!({
        "type":"object",
        "required":["timezone","time"],
        "properties":{
            "timezone":{"type":"string","description":"IANA timezone, such as Europe/Oslo."},
            "skip_missed":{"type":"boolean","description":"Skip missed times instead of catching up the latest one."},
            "time":{"type":"object","required":["kind"],
                "oneOf":[
                    {"required":["hours"],"properties":{"kind":{"const":"interval"}}},
                    {"required":["hour","minute"],"properties":{"kind":{"enum":["once","daily","weekly"]}}}
                ],"properties":{
                "kind":{"enum":["once","daily","weekly","interval"]},
                "hours":{"type":"integer","minimum":1,"maximum":u32::MAX},
                "hour":{"type":"integer","minimum":0,"maximum":23},
                "minute":{"type":"integer","minimum":0,"maximum":59},
                "date":{"type":"string","description":"YYYY-MM-DD for a one-time schedule."},
                "weekdays":{"type":"array","items":{"type":"integer","minimum":1,"maximum":7},"description":"Monday is 1, Sunday is 7. Required for a weekly schedule."}
            }}
        }
    })
}

fn definition_schema() -> Value {
    let agent = json!({
        "type":"object",
        "required":["route","access"],
        "properties":{
            "route":{"type":"object","required":["runtime","billing"],"properties":{
                "runtime":{"enum":["codex","claude","antigravity","opencode"]},
                "billing":{"description":"Use subscription or an object {api: MODEL_ALIAS}.",
                    "oneOf":[{"const":"subscription"},{"type":"object","required":["api"],"properties":{"api":{"type":"string"}}}]}
            }},
            "access":{"type":"string","description":"Native permission preset such as read_only or workspace for Codex, plan or accept_edits for Claude."},
            "model":{"type":["string","null"],"description":"Optional pinned model for the selected account."}
        }
    });
    json!({"definition":{
        "type":"object",
        "required":["title","instructions","primary"],
        "properties":{
            "id":{"type":"string"},
            "revision":{"type":"integer","minimum":0},
            "title":{"type":"string"},
            "instructions":{"type":"string","description":"The ordinary agent task to perform."},
            "enabled":{"type":"boolean"},
            "archived":{"type":"boolean"},
            "project":{"type":["string","null"],"description":"Registered project ID. The host can derive it from the calling project."},
            "folder":{"type":["string","null"],"description":"Absolute working folder on the owner. Defaults to the caller's current work directory."},
            "checkout":{"enum":["folder","worktree"],"description":"Where each run executes: folder (default) uses the configured working folder, or worktree provisions a fresh isolated ox-worktree per run."},
            "gate_command":{"type":["string","null"],"description":"Optional shell command executed on the host in the target checkout before starting the LLM turn (60s timeout by default; configure or disable with gate_timeout_seconds). Exit 0 proceeds; non-zero records a cheap skipped_by_gate run without spending model tokens. Requires a verified YOLO session."},
            "gate_timeout_seconds":{"type":["integer","null"],"minimum":0,"description":"Optional timeout in seconds for gate_command. Omit or set null for the 60s default; set 0 to disable the timeout so gate_command runs until exit or cancellation."},
            "schedule":{"anyOf":[schedule_schema(),{"type":"null"}]},
            "event":{"type":["object","null"],"required":["source","name"],"properties":{
                "source":{"type":"string"},
                "name":{"type":"string"},
                "matches":{"type":"object","description":"Optional exact payload field matches."}
            }},
            "primary":agent,
            "backup":{"anyOf":[agent,{"type":"null"}]},
            "continuing":{"type":"boolean","description":"Wake a continuing lead thread each time."}
        }
    }})
}

pub(super) fn has_tool(name: &str) -> bool {
    TOOLS.iter().any(|tool| tool.name == name)
}

pub(super) fn tools() -> impl Iterator<Item = Value> {
    TOOLS.iter().map(|tool| {
        let mut properties = (tool.properties)();
        properties["host"] = json!({
            "type":"string",
            "description":"Optional linked routine owner name or ID. Defaults to the current OX host."
        });
        json!({
            "name":tool.name,
            "description":tool.description,
            "inputSchema":{
                "type":"object",
                "properties":properties,
                "required":tool.required,
                "additionalProperties":false
            },
            "annotations":{"readOnlyHint":tool.read_only,"destructiveHint":!tool.read_only,"openWorldHint":false}
        })
    })
}

impl Service {
    pub(super) async fn routine_call(
        &self,
        name: &str,
        args: Option<&Value>,
        thread: Option<&str>,
    ) -> Result<Value, String> {
        let tool = TOOLS
            .iter()
            .find(|tool| tool.name == name)
            .ok_or("Unknown routine tool.")?;
        let mut args = match args {
            None => serde_json::Map::new(),
            Some(args) => args
                .as_object()
                .cloned()
                .ok_or("Provide a JSON object for the routine arguments.")?,
        };
        if let Some(missing) = tool.required.iter().find(|key| !args.contains_key(**key)) {
            return Err(format!("Provide {missing}."));
        }
        let host = args.remove("host");
        args.insert("op".into(), json!(tool.op));
        let secrets = self.worker_secrets().await.unwrap_or_default();
        let request = super::redact_value(Value::Object(args), &secrets);
        self.host_call_with_policy(
            json!({"op":"routine","request":request,"host":host}),
            thread,
            crate::provider::WorkersHost::Auto,
            "Routines need a running OX session host. Run `ox host install`.",
        )
        .await
    }
}
