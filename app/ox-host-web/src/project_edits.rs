//! Project edits from a paired phone or desktop, as signed settings requests.
//!
//! A project definition is host configuration: worker rules among it decide
//! where workers run, what an agent may start them with and whether they get
//! YOLO. Like the host's mode policy, every edit therefore travels as a
//! settings request signed for its exact text, not as a frame on the session
//! socket. This module only forwards the typed edit to the session host's own
//! `Client::EditProject` and returns the host's answer; the host validates and
//! saves it.
use super::{App, DENY, ErrCode};
use crate::bridge;
use axum::{Json, http::StatusCode};
use ox_desk_core::host_protocol::{Client, PROJECTS, ProjectEdit, Server, VERSION};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::BufReader,
    time::{Duration, timeout},
};

/// The settings action a client sends; see `client::PairedClient::edit_project`.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ProjectRequest {
    EditProject {
        edit: ProjectEdit,
        /// The projects revision the client last saw, passed to the host as is.
        #[serde(default)]
        revision: Option<u64>,
    },
}

/// Reading a repository's remote can take the host a few seconds; the client
/// waits 12 for the whole request.
const EDIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Frames the host may send before its answer (a hello and status samples).
const MAX_FRAMES: usize = 64;

pub(crate) const OFFLINE: &str = "The OX host did not answer. Try again when it is online.";
const OLDER_HOST: &str =
    "This host does not store projects. Update OX on the host, then try again.";

pub(super) async fn apply(
    app: &App,
    device: &str,
    request: ProjectRequest,
) -> Result<Json<Value>, ErrCode> {
    let ProjectRequest::EditProject { edit, revision } = request;
    {
        let state = app.state.lock().unwrap();
        if !state.alive(device)
            || !matches!(
                state.device_class(device),
                Some(crate::admin::DeviceClass::Phone | crate::admin::DeviceClass::Desktop)
            )
        {
            return Err(DENY);
        }
    }
    let id = format!(
        "settings-project-{:016x}",
        getrandom::u64().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    );
    let reply = match timeout(EDIT_TIMEOUT, forward(app, &id, edit, revision)).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(_)) | Err(_) => json!({"error": OFFLINE}),
    };
    if !app.state.lock().unwrap().alive(device) {
        return Err(DENY);
    }
    Ok(Json(reply))
}

async fn forward(
    app: &App,
    id: &str,
    edit: ProjectEdit,
    revision: Option<u64>,
) -> std::io::Result<Value> {
    let conn = bridge::connect(&app.host).await?;
    let (reader, mut writer) = conn.into_split();
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    match serde_json::from_slice::<Server>(&bridge::line(&mut reader, &mut buf).await?)? {
        Server::Hello { capabilities, .. } if capabilities.iter().any(|c| c == PROJECTS) => {}
        Server::Hello { .. } => return Ok(json!({"error": OLDER_HOST})),
        Server::Error { message, .. } => return Ok(json!({"error": message})),
        _ => return Err(std::io::Error::other("Incompatible session host")),
    }
    bridge::write(
        &mut writer,
        &Client::EditProject {
            id: id.to_owned(),
            edit,
            revision,
        },
    )
    .await?;
    for _ in 0..MAX_FRAMES {
        let bytes = bridge::line(&mut reader, &mut buf).await?;
        // Frames of other kinds, such as host status samples, are skipped.
        let Ok(frame) = serde_json::from_slice::<Server>(&bytes) else {
            continue;
        };
        match frame {
            Server::Projects {
                id: got,
                project,
                projects,
                notes,
                revision,
                new_thread_route,
            } if got == id => {
                let mut reply = json!({
                    "project": project,
                    "projects": projects,
                    "notes": notes,
                    "revision": revision,
                });
                if let Some(route) = new_thread_route {
                    reply["new_thread_route"] = serde_json::to_value(route)?;
                }
                return Ok(reply);
            }
            Server::Error { id: got, message } if got.as_deref().is_none_or(|got| got == id) => {
                return Ok(json!({"error": message}));
            }
            _ => {}
        }
    }
    Err(std::io::Error::other("The host did not answer the edit"))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum RoutineRequest {
    Routine {
        request: ox_desk_core::routines::RoutineRequest,
        #[serde(default)]
        capabilities: std::collections::BTreeSet<String>,
    },
}

pub(super) async fn routine(
    app: &App,
    device: &str,
    request: ox_desk_core::routines::RoutineRequest,
    capabilities: std::collections::BTreeSet<String>,
) -> Result<Json<Value>, ErrCode> {
    {
        let state = app.state.lock().unwrap();
        if !state.alive(device)
            || !matches!(
                state.device_class(device),
                Some(crate::admin::DeviceClass::Phone | crate::admin::DeviceClass::Desktop)
            )
        {
            return Err(DENY);
        }
    }
    let id = format!(
        "settings-routine-{:016x}",
        getrandom::u64().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    );
    let reply = match timeout(
        EDIT_TIMEOUT,
        forward_routine(app, &id, device, request, capabilities),
    )
    .await
    {
        Ok(Ok(reply)) => reply,
        Ok(Err(_)) | Err(_) => json!({"error": OFFLINE}),
    };
    if !app.state.lock().unwrap().alive(device) {
        return Err(DENY);
    }
    Ok(Json(reply))
}

async fn forward_routine(
    app: &App,
    id: &str,
    device: &str,
    request: ox_desk_core::routines::RoutineRequest,
    client_capabilities: std::collections::BTreeSet<String>,
) -> std::io::Result<Value> {
    let conn = bridge::connect(&app.host).await?;
    let (reader, mut writer) = conn.into_split();
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    let (host_version, host_capabilities) =
        match serde_json::from_slice::<Server>(&bridge::line(&mut reader, &mut buf).await?)? {
            Server::Hello {
                version,
                capabilities,
                ..
            } if capabilities
                .iter()
                .any(|value| value == ox_desk_core::routines::CAPABILITY) =>
            {
                (version, capabilities)
            }
            Server::Hello { .. } => {
                return Ok(json!({"error": "Update OX on this host to use routines."}));
            }
            _ => return Err(std::io::Error::other("Incompatible session host")),
        };
    let host_supports_gates = host_capabilities
        .iter()
        .any(|value| value == ox_desk_core::routines::ROUTINE_GATES_CAPABILITY);
    let client_supports_gates =
        client_capabilities.contains(ox_desk_core::routines::ROUTINE_GATES_CAPABILITY);
    if request.uses_steps()
        && !host_capabilities
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::MULTI_STAGE_ROUTINES_CAPABILITY)
    {
        return Ok(json!({"error":"Update this host to use routine steps."}));
    }
    if !host_supports_gates && request.uses_gates_or_worktree() {
        return Ok(
            json!({"error": "Update OX on this host to use routine gate commands or per-run worktrees."}),
        );
    }
    if ox_desk_core::host_protocol::accepts_client_capabilities(host_version, &host_capabilities)
        && ox_desk_core::host_protocol::valid_client_capabilities(&client_capabilities)
        && !client_capabilities.is_empty()
    {
        bridge::write(
            &mut writer,
            &Client::Capabilities {
                capabilities: client_capabilities,
            },
        )
        .await?;
    }
    bridge::write(
        &mut writer,
        &Client::RoutineDevice {
            id: id.into(),
            request,
            device: device.into(),
            routine_gates: host_supports_gates && client_supports_gates,
        },
    )
    .await?;
    for _ in 0..MAX_FRAMES {
        let bytes = bridge::line(&mut reader, &mut buf).await?;
        match serde_json::from_slice::<Server>(&bytes) {
            Ok(Server::Routines { id: got, response }) if got == id => {
                return Ok(serde_json::to_value(response)?);
            }
            Ok(Server::Error { id: got, message })
                if got.as_deref().is_none_or(|got| got == id) =>
            {
                return Ok(json!({"error": message}));
            }
            _ => {}
        }
    }
    Err(std::io::Error::other("The session host did not answer"))
}
