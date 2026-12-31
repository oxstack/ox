//! Desktop controls for remote access by the host's key (local or paired remote host).
use crate::platform::hosts::SavedHost;
pub use ox_host_web::access::Operation;
use ox_host_web::{
    access,
    admin::{Device, LegacyPairing, Pairing, PairingWindow, PendingPair, Reply},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct Report {
    pub access: access::Report,
    /// Authenticated device ID when administering a paired remote host.
    pub self_id: Option<String>,
}
impl From<access::Report> for Report {
    fn from(access: access::Report) -> Self {
        Self {
            access,
            self_id: None,
        }
    }
}
pub fn run(op: Operation) -> Result<Report, String> {
    let paths = ox_host_service::Paths::discover().map_err(|e| e.to_string())?;
    access::run(&paths, op).map(Report::from)
}

#[derive(Deserialize)]
struct RemoteDevices {
    #[serde(default)]
    devices: Vec<Device>,
    #[serde(default)]
    worker_hosts: Vec<Device>,
    #[serde(rename = "self")]
    self_id: Option<String>,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    window: Option<PairingWindow>,
    #[serde(default)]
    pending: Vec<PendingPair>,
    #[serde(default)]
    legacy_tailscale: Vec<LegacyPairing>,
    #[serde(default)]
    confirm_terminal_start: bool,
    #[serde(default = "ox_host_web::admin::default_pairing_expiry_days")]
    pairing_expiry_days: Option<u32>,
}

fn check_error(value: &Value) -> Result<(), String> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(error.to_owned());
    }
    Ok(())
}

pub fn run_remote(host: &SavedHost, op: Operation) -> Result<Report, String> {
    let call = |body: Value| -> Result<Value, String> {
        let reply = host.settings(body).map_err(|e| e.to_string())?;
        check_error(&reply)?;
        Ok(reply)
    };
    let mut pairing: Option<Pairing> = None;
    match op {
        Operation::Status => {}
        Operation::Iroh(_) => {
            return Err("Remote access can only be turned on or off on the host itself.".into());
        }
        Operation::Pair(grants) => {
            let mut request = json!({
                "action": "pair_device",
                "terminal": grants.terminal,
                "worker": grants.worker,
            });
            // Named only when on: a host from before the command grant
            // refuses the field instead of making an invitation without it.
            if grants.commands {
                request["commands"] = true.into();
            }
            let value = call(request).map_err(|error| {
                if grants.commands
                    && (error.contains("does not recognize") || error.contains("did not accept"))
                {
                    ox_host_web::access::OLDER_HOST_COMMANDS.to_owned()
                } else {
                    error
                }
            })?;
            pairing = Some(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
        Operation::PairWorker => {
            let value = call(json!({"action": "invite_worker_host"}))?;
            pairing = Some(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
        Operation::OpenWindow => {
            call(json!({"action": "open_pairing_window"}))?;
        }
        Operation::CloseWindow => {
            call(json!({"action": "close_pairing_window"}))?;
        }
        Operation::ApprovePending { id, terminal } => {
            call(json!({
                "action": "approve_pending",
                "id": id,
                "terminal": terminal,
            }))?;
        }
        Operation::DenyPending { id } => {
            call(json!({"action": "deny_pending", "id": id}))?;
        }
        Operation::Revoke(id) => {
            call(json!({"action": "revoke_device", "id": id}))?;
        }
        Operation::RenameDevice(id, label) => {
            call(json!({"action": "rename_device", "id": id, "label": label}))?;
        }
        Operation::DismissLegacyPairing(id) => {
            call(json!({"action": "dismiss_legacy_pairing", "id": id}))?;
        }
        Operation::TerminalGrant(device_id, allow) => {
            call(json!({
                "action": "terminal_grant",
                "device_id": device_id,
                "allow": allow,
            }))?;
        }
        Operation::ConfirmTerminalStart(enabled) => {
            call(json!({
                "action": "confirm_terminal_start",
                "enabled": enabled,
            }))?;
        }
        Operation::PairingExpiry(days) => {
            call(json!({
                "action": "pairing_expiry",
                "days": days,
            }))?;
        }
        Operation::Relay(choice) => {
            call(json!({"action": "host_relay", "choice": choice}))?;
        }
        Operation::RelayEdit(edit) => {
            call(json!({"action": "host_relay", "edit": edit}))?;
        }
        Operation::HostService(enabled) => {
            call(json!({"action": "host_service", "enabled": enabled}))?;
        }
    }
    let devices_reply: RemoteDevices =
        serde_json::from_value(call(json!({"action": "devices"}))?).map_err(|e| e.to_string())?;
    let relay = host
        .settings(json!({"action": "host_relay"}))
        .ok()
        .and_then(|v| serde_json::from_value(v).ok());
    let host_service = host
        .settings(json!({"action": "host_service"}))
        .ok()
        .and_then(|v| serde_json::from_value(v).ok());
    let mut devices = devices_reply.devices;
    devices.extend(devices_reply.worker_hosts);
    ox_host_web::devices::sort_by_last_used(&mut devices);
    let reply = Reply {
        profile: None,
        push_service: None,
        update: None,
        relay,
        host_service,
        enabled: devices_reply.origin.is_some(),
        port: 0,
        iroh: devices_reply.origin,
        iroh_sockets: Vec::new(),
        iroh_relay: None,
        devices,
        worker_hosts: Vec::new(),
        worker_links: None,
        pairing,
        window: devices_reply.window,
        pending: devices_reply.pending,
        legacy_tailscale: devices_reply.legacy_tailscale,
        confirm_terminal_start: devices_reply.confirm_terminal_start,
        pairing_expiry_days: devices_reply.pairing_expiry_days,
    };
    Ok(Report {
        access: access::Report { host: reply },
        self_id: devices_reply.self_id,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryScopeChoice {
    Project,
    Global,
    Host,
}

impl MemoryScopeChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
            Self::Host => "host",
        }
    }
}

pub enum MemoryAction {
    Reload,
    Add {
        text: String,
        scope: MemoryScopeChoice,
        kind: ox_memory::Kind,
        sensitivity: ox_memory::Sensitivity,
        pin: bool,
        tags: Vec<String>,
        applies_to_capability: Option<String>,
    },
    Edit {
        previous: ox_memory::MemoryEntry,
        text: String,
    },
    Pin(ox_memory::MemoryEntry),
    Reverify(String),
    Keep(String),
    Forget(String),
}

#[derive(Deserialize)]
struct RemoteMemoryReply {
    #[serde(default)]
    entries: Vec<RemoteMemoryEntry>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct RemoteMemoryEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    seq: u64,
    text: String,
    scope: String,
    #[serde(default)]
    scope_value: Option<String>,
    kind: String,
    sensitivity: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    updated_at_ms: u64,
    #[serde(default)]
    source_host: String,
    #[serde(default)]
    saved_here: bool,
    #[serde(default)]
    source_run: Option<String>,
    #[serde(default)]
    verified_at: Option<i64>,
    #[serde(default)]
    verified_host: Option<String>,
    #[serde(default)]
    applies_to_capability: Option<String>,
    #[serde(default)]
    stale_reason: Option<String>,
    #[serde(default)]
    stale_since: Option<i64>,
    #[serde(default)]
    edit: Option<RemoteMemoryEdit>,
}

#[derive(Deserialize)]
struct RemoteMemoryEdit {
    id: String,
    seq: u64,
}

pub fn memory(
    host: &SavedHost,
    project: Option<&std::path::Path>,
    action: MemoryAction,
) -> Result<(String, Vec<ox_memory::MemoryEntry>), String> {
    use ox_memory::{Kind, MemoryEntry, Scope, Sensitivity};

    let mut body = match action {
        MemoryAction::Reload => json!({
            "action": "read_project_memory",
        }),
        MemoryAction::Add {
            text,
            scope,
            kind,
            sensitivity,
            pin,
            tags,
            applies_to_capability,
        } => json!({
            "action": "add_project_memory",
            "text": text,
            "scope": scope.as_str(),
            "kind": kind.as_str(),
            "sensitivity": sensitivity.as_str(),
            "pin": pin,
            "tags": tags,
            "applies_to_capability": applies_to_capability,
        }),
        MemoryAction::Edit { previous, text } => json!({
            "action": "edit_project_memory",
            "id": previous.id,
            "expected_seq": previous.seq,
            "text": text,
        }),
        MemoryAction::Pin(entry) => json!({
            "action": "pin_project_memory",
            "id": entry.id,
            "pin": !entry.pin,
        }),
        MemoryAction::Reverify(id) => json!({
            "action": "reverify_project_memory",
            "id": id,
        }),
        MemoryAction::Keep(id) => json!({
            "action": "keep_project_memory",
            "id": id,
        }),
        MemoryAction::Forget(id) => json!({
            "action": "forget_project_memory",
            "id": id,
        }),
    };
    if let Some(project) = project
        && let Some(map) = body.as_object_mut()
    {
        map.insert("project".into(), json!(project));
    }
    let raw = host.settings(body).map_err(|e| e.to_string())?;
    let reply: RemoteMemoryReply = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if let Some(error) = reply.error {
        return Err(error);
    }
    if matches!(reply.status.as_deref(), Some("stale")) {
        return Err("This memory changed on the host. Refresh it before editing.".into());
    }
    if matches!(reply.status.as_deref(), Some("unavailable")) {
        return Err("This memory is no longer available.".into());
    }
    let mut host_id = String::new();
    let entries = reply
        .entries
        .into_iter()
        .map(|row| {
            let id = if row.id.is_empty() {
                row.edit.as_ref().map(|e| e.id.clone()).unwrap_or_default()
            } else {
                row.id
            };
            let seq = if row.seq == 0 {
                row.edit.as_ref().map_or(0, |e| e.seq)
            } else {
                row.seq
            };
            if row.saved_here && host_id.is_empty() && !row.source_host.is_empty() {
                host_id = row.source_host.clone();
            }
            let scope = match row.scope.as_str() {
                "global" => Scope::Global,
                "host" => Scope::Host(row.scope_value.unwrap_or_default()),
                _ => Scope::Project(row.scope_value.unwrap_or_default()),
            };
            let kind = Kind::parse(&row.kind).unwrap_or(Kind::Preference);
            let sensitivity = Sensitivity::parse(&row.sensitivity).unwrap_or(Sensitivity::Private);
            MemoryEntry {
                id,
                scope,
                kind,
                sensitivity,
                text: row.text,
                tags: row.tags,
                pin: row.pinned,
                created_at_ms: row.updated_at_ms,
                updated_at_ms: row.updated_at_ms,
                source_host: if row.source_host.is_empty() && row.saved_here {
                    host.name.clone()
                } else {
                    row.source_host
                },
                seq,
                deleted: false,
                source_run: row.source_run,
                verified_at: row.verified_at,
                verified_host: row.verified_host,
                applies_to_capability: row.applies_to_capability,
                stale_reason: row.stale_reason,
                stale_since: row.stale_since,
                ..Default::default()
            }
        })
        .collect();
    if host_id.is_empty() {
        host_id = host.name.clone();
    }
    Ok((host_id, entries))
}
