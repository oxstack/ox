//! Same-user, paired-device settings. Separate from session actions and their durable receipts:
//! configuration documents, credentials and pairing codes must never enter the event journal.
use super::{App, DENY, ErrCode, Proof, device};
use crate::client::{NEXT_NONCE_HEADER, STALE_NONCE_HEADER};
use axum::{
    Json,
    extract::State as Extract,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse as _, Response},
};
use ox_desk_core::{
    ports::ox,
    settings_protocol::{self as protocol, Request},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::sync::Semaphore;
pub(super) static HELPERS: Semaphore = Semaphore::const_new(16);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    proof: Proof,
    request: protocol::model::Secret,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum DeviceAction {
    HostModePolicy {
        set: Option<ox_desk_core::host_policy::HostPolicy>,
        before: Option<ox_desk_core::host_policy::HostPolicy>,
    },
    HostProfile {
        edit: Option<crate::host_profile::Edit>,
    },
    PushService {
        edit: Option<crate::push_service::Edit>,
    },
    /// Read or change the host's relay, including configuring an own relay
    /// (`edit: {type: "set", ...}`) or switching choice (`choice`).
    HostRelay {
        #[serde(default)]
        choice: Option<crate::relay::Choice>,
        #[serde(default)]
        edit: Option<crate::relay::Edit>,
    },
    /// Read or toggle whether this host starts at login (`ox host install`).
    HostService {
        #[serde(default)]
        enabled: Option<bool>,
    },
    PushPreferences {
        change: Option<crate::push::PreferenceEdit>,
    },
    Devices,
    /// Invite another device. A device always; terminal access only from a
    /// device that has it; a worker link too when `worker` is set; a host link
    /// that runs commands when `commands` is set, only from a device with
    /// terminal access. A host of the previous release refuses `commands`.
    PairDevice {
        #[serde(default)]
        terminal: bool,
        #[serde(default)]
        worker: bool,
        #[serde(default)]
        commands: bool,
    },
    InviteWorkerHost,
    OpenPairingWindow,
    ClosePairingWindow,
    ApprovePending {
        id: String,
        #[serde(default)]
        terminal: bool,
    },
    DenyPending {
        id: String,
    },
    /// Grant or revoke terminal access on a paired operator device.
    /// Requires the requesting device to already hold terminal access.
    TerminalGrant {
        device_id: String,
        allow: bool,
    },
    /// Read or toggle the opt-in guardrail requiring preview confirmation
    /// before starting paired remote terminals.
    ConfirmTerminalStart {
        #[serde(default)]
        enabled: Option<bool>,
    },
    /// Read or configure operator pairing inactivity expiry (`days: 1..=3650`,
    /// `null`, or `"never"`). Omit `days` to read.
    PairingExpiry {
        #[serde(default, deserialize_with = "deserialize_pairing_expiry")]
        days: Option<Option<u32>>,
    },
    /// Read-only address for one tapped approval. Only a phone may ask.
    LookupApproval {
        reference: String,
    },
    /// Read-only address for a session alert sent to the paired phone.
    LookupSessionAlert {
        reference: String,
    },
    ReadLiveActivity {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
    },
    TrackLiveActivity {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
        turn: String,
        activity: String,
        routing_token: protocol::model::Secret,
    },
    SetLiveActivityAnchor {
        activity: String,
        started_at: i64,
    },
    StopLiveActivity {
        activity: String,
    },
    EditWorkerLink {
        id: String,
        before: crate::admin::WorkerGrant,
        may_launch: bool,
        ceiling: ox_desk_core::modes::Level,
        /// `None` leaves the link's memory-sync grant unchanged.
        #[serde(default)]
        may_sync_memory: Option<bool>,
        #[serde(default)]
        may_accept_moves: Option<bool>,
    },
    RoutineAccess {
        id: String,
        before: crate::admin::WorkerGrant,
        enabled: bool,
    },
    /// Turn a host link's command grant on or off. Only a device with
    /// terminal access may turn it on. Off ends the link's open shells.
    CommandAccess {
        id: String,
        before: crate::admin::WorkerGrant,
        enabled: bool,
    },
    HostUpdate {
        command: crate::host_updates::Command,
    },
    RenameDevice {
        id: String,
        label: String,
    },
    DismissLegacyPairing {
        id: String,
    },
    RevokeDevice {
        id: String,
    },
    /// Status for this caller's own paired phone, with an opt-in hint version.
    NativePushStatus {
        routing_hint_version: Option<u8>,
    },
    /// Opt in this caller's own paired phone. There is deliberately no device
    /// field: the authenticated paired id is the only one that can be bound.
    NativePushEnable {
        provider: crate::push_relay::Provider,
        routing_token: String,
        #[serde(default)]
        approval_actions: bool,
    },
    /// Disable this caller's own paired phone and revoke it at the relay.
    NativePushDisable,
    /// Read or change the authenticated phone's typed session-alert opt-in.
    /// The reply is the capability the host can promise and the stored value.
    NativeFcmSessionAlerts {
        enabled: Option<bool>,
    },
    /// Change how the caller's existing FCM enrollment delivers approvals.
    NativePushFcmActionMode {
        enabled: bool,
    },
    /// Read or change the authenticated phone's notification-action opt-in.
    NativePushApprovalActions {
        enabled: Option<bool>,
        /// Ask the reply to state whether the configured relay can deliver
        /// the fixed approval-action category. Absent keeps the reply's
        /// original `{"enabled": bool}` shape for older callers.
        include_support: Option<bool>,
    },
}

fn deserialize_pairing_expiry<'de, D>(deserializer: D) -> Result<Option<Option<u32>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Days(u32),
        Text(String),
    }
    match Option::<Raw>::deserialize(deserializer)? {
        None => Ok(Some(None)),
        Some(Raw::Days(d)) => Ok(Some(Some(d))),
        Some(Raw::Text(s)) if s.eq_ignore_ascii_case("never") => Ok(Some(None)),
        Some(Raw::Text(other)) => Err(serde::de::Error::custom(format!(
            "invalid pairing expiry '{other}'"
        ))),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum BehaviorAction {
    ReadBehavior,
    SaveBehavior {
        revision: String,
        behavior: ox_desk_core::desktop_behavior::Behavior,
    },
}

/// The native push lifecycle requested by one authenticated paired phone.
enum NativePush {
    Status {
        routing_hint_version: Option<u8>,
    },
    Enable {
        provider: crate::push_relay::Provider,
        routing_token: String,
        approval_actions: bool,
    },
    Disable,
    SessionAlerts {
        enabled: Option<bool>,
    },
    FcmActionMode(bool),
}

impl NativePush {
    fn from_device_action(action: &DeviceAction) -> Option<Self> {
        match action {
            DeviceAction::NativePushStatus {
                routing_hint_version,
            } => Some(Self::Status {
                routing_hint_version: *routing_hint_version,
            }),
            DeviceAction::NativePushEnable {
                provider,
                routing_token,
                approval_actions,
            } => Some(Self::Enable {
                provider: *provider,
                routing_token: routing_token.clone(),
                approval_actions: *approval_actions,
            }),
            DeviceAction::NativePushDisable => Some(Self::Disable),
            DeviceAction::NativeFcmSessionAlerts { enabled } => {
                Some(Self::SessionAlerts { enabled: *enabled })
            }
            DeviceAction::NativePushFcmActionMode { enabled } => {
                Some(Self::FcmActionMode(*enabled))
            }
            _ => None,
        }
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", deny_unknown_fields)]
enum MemoryAction {
    #[serde(rename = "read_project_memory")]
    Read {
        #[serde(default)]
        project: Option<PathBuf>,
    },
    #[serde(rename = "add_project_memory")]
    Add {
        #[serde(default)]
        project: Option<PathBuf>,
        text: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        kind: Option<ox_memory::Kind>,
        #[serde(default)]
        sensitivity: Option<ox_memory::Sensitivity>,
        #[serde(default)]
        pin: bool,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        applies_to_capability: Option<String>,
        #[serde(default)]
        source_run: Option<String>,
    },
    #[serde(rename = "edit_project_memory")]
    Edit {
        #[serde(default)]
        project: Option<PathBuf>,
        id: String,
        expected_seq: u64,
        text: String,
    },
    #[serde(rename = "pin_project_memory")]
    Pin {
        #[serde(default)]
        project: Option<PathBuf>,
        id: String,
        pin: bool,
    },
    #[serde(rename = "reverify_project_memory")]
    Reverify {
        #[serde(default)]
        project: Option<PathBuf>,
        id: String,
    },
    #[serde(rename = "keep_project_memory")]
    Keep {
        #[serde(default)]
        project: Option<PathBuf>,
        id: String,
    },
    #[serde(rename = "forget_project_memory")]
    Forget {
        #[serde(default)]
        project: Option<PathBuf>,
        id: String,
    },
}
impl MemoryAction {
    fn apply(self, path: PathBuf, host: &str) -> Result<Value, ox_memory::MemoryError> {
        use ox_memory::{
            EditOutcome, FreshnessContext, Kind, MemoryProvenance, MemoryStore, NewMemory,
            ReverifyOutcome, Scope, Sensitivity, now_secs,
        };

        let project_path = match &self {
            Self::Read { project }
            | Self::Add { project, .. }
            | Self::Edit { project, .. }
            | Self::Pin { project, .. }
            | Self::Reverify { project, .. }
            | Self::Keep { project, .. }
            | Self::Forget { project, .. } => project.as_ref(),
        };
        let canonical = match project_path {
            Some(project) => {
                if !project.is_absolute() {
                    return Err(ox_memory::MemoryError::InvalidInput(
                        "Open a project before using OX Memory.".into(),
                    ));
                }
                Some(ox_memory::canonical_project_id(project))
            }
            None => None,
        };
        let freshness_ctx = FreshnessContext::for_local_host(host, std::iter::empty());
        let store = MemoryStore::open(path);
        let edit_status = match self {
            Self::Read { .. } => None,
            Self::Add {
                text,
                scope,
                kind,
                sensitivity,
                pin,
                tags,
                applies_to_capability,
                source_run,
                ..
            } => {
                let target_scope = match scope.as_deref().map(str::trim) {
                    Some("global") => Scope::Global,
                    Some("host") => Scope::Host(host.to_owned()),
                    Some("project") | None => match &canonical {
                        Some(project) => Scope::Project(project.clone()),
                        None => Scope::Global,
                    },
                    Some(other) => {
                        return Err(ox_memory::MemoryError::InvalidInput(format!(
                            "Unknown memory scope '{other}'. Expected global, project, or host."
                        )));
                    }
                };
                let resolved_kind = kind.unwrap_or(Kind::Preference);
                let has_cap = applies_to_capability
                    .as_deref()
                    .is_some_and(|c| !c.trim().is_empty());
                let provenance = MemoryProvenance {
                    source_run,
                    verified_at: (resolved_kind == Kind::Fact || has_cap)
                        .then_some(freshness_ctx.now_secs),
                    verified_host: (resolved_kind == Kind::Fact || has_cap)
                        .then(|| host.to_owned()),
                    applies_to_capability,
                };
                store.upsert_with_provenance(
                    NewMemory {
                        id: None,
                        scope: target_scope,
                        kind: resolved_kind,
                        sensitivity: sensitivity.unwrap_or(Sensitivity::Private),
                        text,
                        tags,
                        pin,
                        source_host: host.to_owned(),
                    },
                    provenance,
                )?;
                None
            }
            Self::Edit {
                id,
                expected_seq,
                text,
                ..
            } => {
                let outcome = match &canonical {
                    Some(project) => {
                        store.edit_for_project(project, &id, expected_seq, &text, host)?
                    }
                    None => store.edit_entry(&id, expected_seq, &text, host)?,
                };
                Some(match outcome {
                    EditOutcome::Saved(_) => "saved",
                    EditOutcome::Stale => "stale",
                    EditOutcome::Unavailable => "unavailable",
                })
            }
            Self::Pin { id, pin, .. } => {
                match &canonical {
                    Some(project) => {
                        store.set_pin_for_project(project, &id, pin, host)?;
                    }
                    None => {
                        store.set_pin(&id, pin, host)?;
                    }
                }
                Some("saved")
            }
            Self::Reverify { id, .. } => {
                let outcome = match &canonical {
                    Some(project) => store.reverify_for_project(
                        project,
                        &id,
                        host,
                        Some(&freshness_ctx.current_capabilities),
                        now_secs(),
                    )?,
                    None => store.reverify(
                        &id,
                        host,
                        Some(&freshness_ctx.current_capabilities),
                        now_secs(),
                    )?,
                };
                Some(match outcome {
                    ReverifyOutcome::Verified(_) => "verified",
                    ReverifyOutcome::StillStale { .. } => "still_stale",
                })
            }
            Self::Keep { id, .. } => {
                match &canonical {
                    Some(project) => {
                        store.keep_fresh_for_project(project, &id, host)?;
                    }
                    None => {
                        store.keep_fresh(&id, host)?;
                    }
                }
                Some("saved")
            }
            Self::Forget { id, .. } => {
                match &canonical {
                    Some(project) => {
                        store.forget_for_project(project, &id, host)?;
                    }
                    None => {
                        store.forget(&id, host)?;
                    }
                }
                Some("deleted")
            }
        };
        let entries = match &canonical {
            Some(project) => store.list_for_project_id(project, host, Sensitivity::LocalOnly)?,
            None => store.list(None, None, Sensitivity::LocalOnly)?,
        };
        let entries: Vec<_> = entries
            .into_iter()
            .map(|raw_entry| {
                let entry = raw_entry.with_evaluated_freshness(&freshness_ctx);
                let scope_value = match &entry.scope {
                    Scope::Global => None,
                    Scope::Project(v) | Scope::Host(v) => Some(v.as_str()),
                };
                let mut row = json!({
                    "id": entry.id,
                    "seq": entry.seq,
                    "text": entry.text,
                    "scope": entry.scope.short_label(),
                    "scope_value": scope_value,
                    "kind": entry.kind.as_str(),
                    "sensitivity": entry.sensitivity.as_str(),
                    "pinned": entry.pin,
                    "tags": entry.tags,
                    "updated_at_ms": entry.updated_at_ms,
                    "source_host": entry.source_host,
                    "saved_here": entry.source_host == host,
                    "edit": {"id": entry.id, "seq": entry.seq},
                });
                if let Some(map) = row.as_object_mut() {
                    if let Some(v) = entry.source_run {
                        map.insert("source_run".into(), v.into());
                    }
                    if let Some(v) = entry.verified_at {
                        map.insert("verified_at".into(), v.into());
                    }
                    if let Some(v) = entry.verified_host {
                        map.insert("verified_host".into(), v.into());
                    }
                    if let Some(v) = entry.applies_to_capability {
                        map.insert("applies_to_capability".into(), v.into());
                    }
                    if let Some(v) = entry.stale_reason {
                        map.insert("stale_reason".into(), v.into());
                    }
                    if let Some(v) = entry.stale_since {
                        map.insert("stale_since".into(), v.into());
                    }
                }
                row
            })
            .collect();
        let mut result = json!({"entries": entries});
        if let Some(status) = edit_status {
            result["status"] = status.into();
        }
        Ok(result)
    }
}

/// Signed settings requests, with the next nonce in the reply for a client that asks.
///
/// A client that sends [`NEXT_NONCE_HEADER`]` = 1` gets a fresh settings challenge in
/// the same header of a successful reply, so its next settings request needs no
/// `/api/challenge` round trip. The nonce is the one `/api/challenge` would have
/// issued to this request: the same device, purpose, single use, lifetime and
/// per-device limit, minted only after this request's own signature was verified.
/// A refusal of a nonce this host did not hold carries [`STALE_NONCE_HEADER`]: nothing
/// ran, and the client may sign the request again with a fresh challenge.
pub(super) async fn settings(
    Extract(app): Extract<App>,
    peer: Option<axum::Extension<super::iroh_serve::PeerEndpoint>>,
    headers: HeaderMap,
    body: Result<Json<Envelope>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let wants_next = headers
        .get(NEXT_NONCE_HEADER)
        .is_some_and(|value| value.as_bytes() == b"1");
    let held = match &body {
        Ok(Json(envelope)) => app
            .state
            .lock()
            .unwrap()
            .holds_challenge(&envelope.proof.nonce),
        Err(_) => true,
    };
    match settings_request(&app, &headers, body).await {
        Ok(reply) => {
            let mut response = reply.into_response();
            if wants_next && let Ok(id) = device(&app, &headers) {
                if let Some(axum::Extension(peer)) = &peer {
                    super::note_endpoint(&app, &id, &peer.0).await;
                }
                let mut state = app.state.lock().unwrap();
                if let Some(nonce) = state
                    .challenge(
                        &id,
                        crate::state::Purpose::Settings,
                        Some(super::reported_identity(&headers)),
                    )
                    .and_then(|nonce| HeaderValue::from_str(&nonce).ok())
                {
                    response.headers_mut().insert(NEXT_NONCE_HEADER, nonce);
                }
            }
            response
        }
        Err(code) if code == DENY && !held => {
            ([(STALE_NONCE_HEADER, HeaderValue::from_static("1"))], code).into_response()
        }
        Err(code) => code.into_response(),
    }
}

async fn settings_request(
    app: &App,
    headers: &HeaderMap,
    body: Result<Json<Envelope>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, ErrCode> {
    let app = app.clone();
    let headers = headers.clone();
    let id = device(&app, &headers)?;
    let Json(body) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    let text = body.request.expose();
    let device_action = serde_json::from_str::<DeviceAction>(text).ok();
    let native_push = device_action
        .as_ref()
        .and_then(NativePush::from_device_action);
    {
        let mut state = app.state.lock().unwrap();
        if !state.prove_settings(&id, &body.proof.nonce, &body.proof.signature, text) {
            return Err(DENY);
        }
        if native_push.is_some() {
            // Native push is a phone lifecycle. A paired desktop or worker
            // host has no provider token to enroll, and an expired or removed
            // pairing must not reach the enrollment file at all.
            if !state.alive(&id)
                || state.device_class(&id) != Some(crate::admin::DeviceClass::Phone)
            {
                return Err(DENY);
            }
        } else if let Some(op) = &device_action {
            match op {
                DeviceAction::LookupApproval { reference }
                | DeviceAction::LookupSessionAlert { reference } => {
                    if state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
                        return Err(DENY);
                    }
                    if !crate::approval_ref::is_ref(reference) {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
                DeviceAction::ReadLiveActivity { thread, .. } => {
                    if state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
                        return Err(DENY);
                    }
                    if thread.is_empty() || thread.len() > 512 {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
                DeviceAction::TrackLiveActivity {
                    thread,
                    turn,
                    activity,
                    routing_token,
                    ..
                } => {
                    if state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
                        return Err(DENY);
                    }
                    let token = routing_token.expose();
                    if thread.is_empty()
                        || thread.len() > 512
                        || turn.is_empty()
                        || turn.len() > 512
                        || !crate::approval_ref::is_ref(activity)
                        || !(64..=200).contains(&token.len())
                        || !token
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
                DeviceAction::SetLiveActivityAnchor {
                    activity,
                    started_at,
                } => {
                    if state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
                        return Err(DENY);
                    }
                    if !crate::approval_ref::is_ref(activity)
                        || !(978_307_200..=9_007_199_254_740_991).contains(started_at)
                    {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
                DeviceAction::StopLiveActivity { activity } => {
                    if state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
                        return Err(DENY);
                    }
                    if !crate::approval_ref::is_ref(activity) {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                }
                DeviceAction::ClosePairingWindow => {
                    state.close_window();
                    return Ok(Json(json!({"status":"closed"})));
                }
                _ => {}
            }
        }
    }
    if native_push.is_none()
        && let Some(op) = &device_action
    {
        let data = match op {
            DeviceAction::HostUpdate { .. }
            | DeviceAction::HostService { .. }
            | DeviceAction::Devices
            | DeviceAction::LookupApproval { .. }
            | DeviceAction::LookupSessionAlert { .. }
            | DeviceAction::ReadLiveActivity { .. }
            | DeviceAction::TrackLiveActivity { .. }
            | DeviceAction::SetLiveActivityAnchor { .. }
            | DeviceAction::StopLiveActivity { .. } => None,
            DeviceAction::ClosePairingWindow => {
                unreachable!("handled under fast lock above")
            }
            DeviceAction::DenyPending { id: pending_id } => {
                let caller = id.clone();
                let pending_id = pending_id.clone();
                super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.deny_pending(&pending_id);
                    Ok(())
                })
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                })?;
                Some(json!({"status":"denied"}))
            }
            DeviceAction::PushPreferences { change } => {
                let caller = id.clone();
                let change = *change;
                let pref = super::run_state_disk(
                    &app,
                    move |state| state.prepare_push_preferences(&caller, change),
                    |state, _| state.signal(),
                )
                .await
                .map_err(|error| {
                    if error.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                })?;
                Some(json!(pref))
            }
            DeviceAction::NativePushApprovalActions {
                enabled,
                include_support,
            } => {
                let support = if include_support.unwrap_or(false) {
                    let dir = app.state.lock().unwrap().dir().to_owned();
                    let supported = tokio::task::spawn_blocking(move || {
                        crate::push_service::PushService::read(&dir)
                            .map(|s| s.supports_approval_actions())
                    })
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                    Some(supported)
                } else {
                    None
                };
                // A phone that asked for the capability may not persist
                // an enable the configured relay cannot honor. Disable
                // stays available, and a legacy caller keeps its old
                // behavior.
                if support == Some(false) && *enabled == Some(true) {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let caller = id.clone();
                let enabled = *enabled;
                let enabled = super::run_state_disk(
                    &app,
                    move |state| state.prepare_approval_actions(&caller, enabled),
                    |_, _| {},
                )
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .ok_or(DENY)?;
                let mut reply = json!({ "enabled": enabled });
                if let Some(support) = support {
                    reply["support"] = support.into();
                }
                Some(reply)
            }
            DeviceAction::HostModePolicy { set, before } => {
                let (set, before) = (*set, *before);
                if set.is_none() && before.is_some() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let caller = id.clone();
                let policy = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    match (set, before) {
                        (Some(set), Some(before)) => state.save_mode_policy(set, before),
                        (_, None) => state.mode_policy(set),
                        (None, Some(_)) => unreachable!(),
                    }
                })
                .await
                .map_err(|error| match error.kind() {
                    std::io::ErrorKind::PermissionDenied => DENY,
                    std::io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                })?;
                Some(json!({"policy": policy}))
            }
            DeviceAction::PushService { edit } => {
                let edit = edit.clone();
                let caller = id.clone();
                let service = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.push_service(edit)
                })
                .await
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::PermissionDenied => DENY,
                    std::io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_REQUEST,
                })?;
                Some(json!(service))
            }
            DeviceAction::HostRelay { choice, edit } => {
                let (choice, edit) = (*choice, edit.clone());
                if choice.is_some() && edit.is_some() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let persist_lock = { app.state.lock().unwrap().persist_lock() };
                let _guard = persist_lock.lock().await;
                let dir = {
                    let state = app.state.lock().unwrap();
                    if !state.alive(&id) {
                        return Err(DENY);
                    }
                    state.dir().to_owned()
                };
                match (choice, edit) {
                    (Some(_), Some(_)) => unreachable!(),
                    (None, Some(edit)) => {
                        let status = tokio::task::spawn_blocking(move || {
                            crate::relay::apply(&dir, edit)?;
                            Ok::<_, std::io::Error>(crate::relay::status(&dir))
                        })
                        .await
                        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                        match status {
                            Ok(status) => {
                                crate::relay::wake();
                                Some(json!(status))
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                                return Ok(Json(json!({
                                    "error": safe_error(&e.to_string())
                                })));
                            }
                            Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
                        }
                    }
                    (Some(choice), None) => {
                        let status = tokio::task::spawn_blocking(move || {
                            crate::relay::apply(&dir, crate::relay::Edit::Use { choice })?;
                            Ok::<_, std::io::Error>(crate::relay::status(&dir))
                        })
                        .await
                        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                        .map_err(|e| {
                            if e.kind() == std::io::ErrorKind::InvalidInput {
                                StatusCode::BAD_REQUEST
                            } else {
                                StatusCode::INTERNAL_SERVER_ERROR
                            }
                        })?;
                        crate::relay::wake();
                        Some(json!(status))
                    }
                    // A phone that just vouched for this host reads
                    // this: ask the gate again soon.
                    (None, None) => {
                        crate::relay::peer_connected();
                        let status =
                            tokio::task::spawn_blocking(move || crate::relay::status(&dir))
                                .await
                                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                        Some(json!(status))
                    }
                }
            }
            DeviceAction::HostProfile { edit } => {
                let edit = edit.clone();
                let caller = id.clone();
                let profile = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.host_profile(edit)
                })
                .await
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::PermissionDenied => DENY,
                    std::io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_REQUEST,
                })?;
                Some(json!(profile))
            }
            DeviceAction::OpenPairingWindow => {
                let caller = id.clone();
                let window = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.open_window()
                })
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::CONFLICT
                    }
                })?;
                Some(serde_json::to_value(window).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?)
            }
            DeviceAction::ApprovePending {
                id: pending_id,
                terminal,
            } => {
                let caller = id.clone();
                let pending_id = pending_id.clone();
                let terminal = *terminal;
                super::run_state(&app, move |state| {
                    if !state.alive(&caller)
                        || (terminal && state.terminal_generation(&caller).is_none())
                    {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Denied",
                        ));
                    }
                    state
                        .approve_pending_with_terminal(&pending_id, terminal)
                        .ok_or_else(|| std::io::Error::other("conflict"))
                })
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::CONFLICT
                    }
                })?;
                Some(json!({"status":"approved"}))
            }
            DeviceAction::TerminalGrant { device_id, allow } => {
                let caller = id.clone();
                let target = device_id.clone();
                let target_commit = device_id.clone();
                let allow = *allow;
                let res = super::run_state_disk(
                    &app,
                    move |state| {
                        if state.terminal_generation(&caller).is_none() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "Denied",
                            ));
                        }
                        Ok((state.prepare_terminal_grant(&target, allow)?, ()))
                    },
                    move |state, _| state.commit_terminal_grant(&target_commit),
                )
                .await;
                Some(match res {
                    Ok(()) => json!({"status":"applied"}),
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        return Err(DENY);
                    }
                    Err(error) => json!({"error": safe_error(&error.to_string())}),
                })
            }
            DeviceAction::ConfirmTerminalStart { enabled } => {
                if let Some(enabled) = *enabled {
                    let caller = id.clone();
                    super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller) {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Device expired",
                                ));
                            }
                            Ok((state.prepare_set_confirm_terminal_start(enabled)?, ()))
                        },
                        |state, _| state.signal(),
                    )
                    .await
                    .map_err(|e| {
                        if e.kind() == std::io::ErrorKind::PermissionDenied {
                            DENY
                        } else {
                            StatusCode::INTERNAL_SERVER_ERROR
                        }
                    })?;
                }
                let confirm = app.state.lock().unwrap().confirm_terminal_start();
                Some(json!({
                    "confirm_terminal_start": confirm
                }))
            }
            DeviceAction::PairingExpiry { days } => {
                if let Some(days) = *days {
                    let caller = id.clone();
                    super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller) {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Device expired",
                                ));
                            }
                            Ok((state.prepare_set_inactive_expiry_days(days)?, ()))
                        },
                        |state, _| state.signal(),
                    )
                    .await
                    .map_err(|e| match e.kind() {
                        std::io::ErrorKind::PermissionDenied => DENY,
                        std::io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
                        _ => StatusCode::INTERNAL_SERVER_ERROR,
                    })?;
                }
                let days = app.state.lock().unwrap().inactive_expiry_days();
                Some(json!({
                    "days": days
                }))
            }
            DeviceAction::PairDevice {
                terminal,
                worker,
                commands,
            } => {
                let caller = id.clone();
                let grants = crate::admin::Grants {
                    device: true,
                    terminal: *terminal,
                    worker: *worker,
                    commands: *commands,
                };
                let invite = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.device_invite(&caller, grants)
                })
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::CONFLICT
                    }
                })?;
                Some(serde_json::to_value(invite).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?)
            }
            DeviceAction::InviteWorkerHost => {
                let caller = id.clone();
                let invite = super::run_state(&app, move |state| {
                    if !state.alive(&caller) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "Device expired",
                        ));
                    }
                    state.worker_invite(&caller)
                })
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::CONFLICT
                    }
                })?;
                Some(json!(invite))
            }
            DeviceAction::EditWorkerLink {
                id: target,
                before,
                may_launch,
                ceiling,
                may_sync_memory,
                may_accept_moves,
            } => {
                let caller = id.clone();
                let target = target.clone();
                let before = before.clone();
                let (may_launch, ceiling, may_sync_memory, may_accept_moves) =
                    (*may_launch, *ceiling, *may_sync_memory, *may_accept_moves);
                Some(
                    match super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller) {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Device expired",
                                ));
                            }
                            Ok((
                                Some(state.prepare_edit_worker(
                                    &target,
                                    &before,
                                    may_launch,
                                    ceiling,
                                    may_sync_memory,
                                    may_accept_moves,
                                )?),
                                (),
                            ))
                        },
                        |state, _| state.signal(),
                    )
                    .await
                    {
                        Ok(()) => json!({"status":"applied"}),
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            return Err(DENY);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            json!({"error": e.to_string()})
                        }
                        Err(_) => return Err(StatusCode::CONFLICT),
                    },
                )
            }
            DeviceAction::RoutineAccess {
                id: target,
                before,
                enabled,
            } => {
                let caller = id.clone();
                let target = target.clone();
                let before = before.clone();
                let enabled = *enabled;
                Some(
                    match super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller) {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Device expired",
                                ));
                            }
                            Ok((
                                Some(state.prepare_routine_access(&target, &before, enabled)?),
                                (),
                            ))
                        },
                        |state, _| state.signal(),
                    )
                    .await
                    {
                        Ok(()) => json!({"status":"applied"}),
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            return Err(DENY);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            json!({"error": error.to_string()})
                        }
                        Err(_) => return Err(StatusCode::CONFLICT),
                    },
                )
            }
            DeviceAction::CommandAccess {
                id: target,
                before,
                enabled,
            } => {
                let caller = id.clone();
                let target = target.clone();
                let before = before.clone();
                let enabled = *enabled;
                // The host's shell watcher ends the link's shells on
                // the change this signals.
                Some(
                    match super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller)
                                || (enabled && state.terminal_generation(&caller).is_none())
                            {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Denied",
                                ));
                            }
                            Ok((
                                Some(state.prepare_command_access(&target, &before, enabled)?),
                                (),
                            ))
                        },
                        |state, _| state.signal(),
                    )
                    .await
                    {
                        Ok(()) => json!({"status":"applied"}),
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            return Err(DENY);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            json!({"error": error.to_string()})
                        }
                        Err(_) => return Err(StatusCode::CONFLICT),
                    },
                )
            }
            DeviceAction::RenameDevice { id: target, label } => {
                let caller = id.clone();
                let target = target.clone();
                let label = label.clone();
                Some(
                    match super::run_state_disk(
                        &app,
                        move |state| {
                            if !state.alive(&caller) {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    "Device expired",
                                ));
                            }
                            Ok((state.prepare_rename_device(&target, &label)?, ()))
                        },
                        |_, _| {},
                    )
                    .await
                    {
                        Ok(()) => json!({"status":"applied"}),
                        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                            return Err(DENY);
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                            ) =>
                        {
                            json!({"error": error.to_string()})
                        }
                        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
                    },
                )
            }
            DeviceAction::DismissLegacyPairing { id: target } => {
                let caller = id.clone();
                let target = target.clone();
                super::run_state_disk(
                    &app,
                    move |state| {
                        if !state.alive(&caller) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "Device expired",
                            ));
                        }
                        Ok((state.prepare_dismiss_legacy_pairing(&target)?, ()))
                    },
                    |_, _| {},
                )
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                })?;
                Some(json!({"status":"applied"}))
            }
            DeviceAction::RevokeDevice { id: target } => {
                let caller = id.clone();
                let target_prep = target.clone();
                let target_commit = target.clone();
                super::run_state_disk(
                    &app,
                    move |state| {
                        if !state.alive(&caller) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "Device expired",
                            ));
                        }
                        Ok((Some(state.prepare_revoke(&target_prep)?), ()))
                    },
                    move |state, _| state.commit_revoke(&target_commit),
                )
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        DENY
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                })?;
                Some(json!({"status":"applied"}))
            }
            // Handled after this lock is released.
            DeviceAction::NativePushStatus { .. }
            | DeviceAction::NativePushEnable { .. }
            | DeviceAction::NativePushDisable
            | DeviceAction::NativeFcmSessionAlerts { .. }
            | DeviceAction::NativePushFcmActionMode { .. } => {
                unreachable!("native push after proof")
            }
        };
        if let Some(data) = data {
            return Ok(Json(data));
        }
    }
    if matches!(device_action, Some(DeviceAction::Devices)) {
        let reply = super::device_reply(&app, None).await;
        let state = app.state.lock().unwrap();
        if !state.alive(&id) {
            return Err(DENY);
        }
        return Ok(Json(json!({
            "devices": reply.devices,
            "worker_hosts": reply.worker_hosts,
            "self": id,
            "origin": reply.iroh,
            "window": reply.window,
            "pending": reply.pending,
            "legacy_tailscale": reply.legacy_tailscale,
            "confirm_terminal_start": reply.confirm_terminal_start,
            "pairing_expiry_days": reply.pairing_expiry_days,
            "host_name": state.display_name(),
            "legacy_tailscale_help": (!reply.legacy_tailscale.is_empty())
                .then_some(crate::LEGACY_TAILSCALE_HELP),
        })));
    }
    if let Some(action) = native_push {
        return match action {
            NativePush::SessionAlerts { enabled } => {
                apply_native_fcm_session_alerts(&app, &id, enabled).await
            }
            action => apply_native_push(&app, &id, action).await,
        };
    }
    if let Some(DeviceAction::LookupApproval { reference }) = &device_action {
        // Bound the global-snapshot work before opening the host socket. The
        // shared helper slots keep a phone from multiplying host connections.
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let data = match super::approval_lookup::lookup(&app, reference).await {
            Ok(data) => data,
            // A host that is offline, slow or speaking another version gets
            // one fixed answer; no OS error or reference crosses the boundary.
            Err(_) => json!({"error": super::approval_lookup::OFFLINE}),
        };
        if !app.state.lock().unwrap().alive(&id) {
            return Err(DENY);
        }
        return Ok(Json(data));
    }
    if let Some(DeviceAction::LookupSessionAlert { reference }) = &device_action {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let data = match crate::push::lookup_session_alert(&app, &id, reference).await {
            Ok(Some(target)) => json!({
                "status": "available",
                "scope": target.scope,
                "thread": target.thread,
            }),
            Ok(None) => json!({"status": "unavailable"}),
            Err(_) => json!({"error": super::approval_lookup::OFFLINE}),
        };
        let state = app.state.lock().unwrap();
        if !state.alive(&id) || state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
            return Err(DENY);
        }
        return Ok(Json(data));
    }
    if let Some(DeviceAction::TrackLiveActivity {
        scope,
        thread,
        turn,
        activity,
        routing_token,
    }) = &device_action
    {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let token = crate::push_relay::RoutingToken::new(routing_token.expose())
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let tracking = crate::live_activity::track(
            &app,
            &id,
            scope.clone(),
            thread.clone(),
            turn.clone(),
            activity.clone(),
            token,
        )
        .await;
        return Ok(Json(json!({"tracking": tracking})));
    }
    if let Some(DeviceAction::SetLiveActivityAnchor {
        activity,
        started_at,
    }) = &device_action
    {
        let tracking = app.push_relay.as_ref().is_some_and(|service| {
            service
                .live_activities
                .set_anchor(&id, activity, *started_at)
        });
        return Ok(Json(json!({"tracking": tracking})));
    }
    if let Some(DeviceAction::StopLiveActivity { activity }) = &device_action {
        if let Some(service) = &app.push_relay {
            service.live_activities.clear(&id, activity);
        }
        return Ok(Json(json!({"tracking": false})));
    }
    if let Some(DeviceAction::ReadLiveActivity { scope, thread }) = &device_action {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let result = crate::live_activity::read(&app, scope, thread).await;
        let state = app.state.lock().unwrap();
        if !state.alive(&id) || state.device_class(&id) != Some(crate::admin::DeviceClass::Phone) {
            return Err(DENY);
        }
        return Ok(Json(json!(result)));
    }
    // Project definitions, worker rules included, are host configuration: the
    // signature above covers this exact edit, and the session host applies it.
    if let Ok(super::project_edits::RoutineRequest::Routine {
        request,
        capabilities,
    }) = serde_json::from_str(text)
    {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        return super::project_edits::routine(&app, &id, request, capabilities).await;
    }
    if let Ok(request) = serde_json::from_str::<super::project_edits::ProjectRequest>(text) {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        return super::project_edits::apply(&app, &id, request).await;
    }
    if let Ok(action) = serde_json::from_str::<super::worker_links::Action>(text) {
        return super::worker_links::apply(app, id, action).await;
    }
    if let Ok(action) = serde_json::from_str::<super::key_transfer::KeyAction>(text) {
        return super::key_transfer::apply(app, id, action).await;
    }
    if let Some(DeviceAction::HostUpdate { command }) = device_action {
        let active = app.state.clone();
        return tokio::task::spawn_blocking(move || {
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            let status = crate::host_updates::control(command).map_err(|_| StatusCode::CONFLICT)?;
            Ok(Json(
                serde_json::to_value(status).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            ))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    if let Some(DeviceAction::HostService { enabled }) = device_action {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let active = app.state.clone();
        let socket = (*app.host).clone();
        let requester = id.clone();
        return tokio::task::spawn_blocking(move || {
            let state_dir = {
                let state = active.lock().unwrap();
                if !state.alive(&requester) {
                    return Err(DENY);
                }
                state.dir().to_owned()
            };
            let paths = ox_host_service::Paths { socket, state_dir };
            let (reply, should_stop) = match crate::host_service::apply(&paths, enabled) {
                Ok(status) => {
                    let stopping = status.stopping;
                    (
                        serde_json::to_value(status)
                            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
                        stopping,
                    )
                }
                Err(error) => (
                    json!({"error": crate::host_service::safe_error_message(&error)}),
                    false,
                ),
            };
            if !active.lock().unwrap().alive(&requester) {
                return Err(DENY);
            }
            if should_stop {
                crate::host_service::schedule_service_stop(paths.state_dir);
            }
            Ok(Json(reply))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    // Type-check and allowlist before a helper can open files. In particular raw v1 Read/Save/Key
    // and profile-directory requests are unavailable through the phone.
    if let Ok(action) = serde_json::from_str::<super::project_picker::ProjectAction>(text) {
        let _slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        return super::project_picker::apply(&app, &id, action).await;
    }
    if let Ok(memory) = serde_json::from_str::<MemoryAction>(text) {
        let slot = HELPERS
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let active = app.state.clone();
        let requester = id.clone();
        let data = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let (path, host) = {
                let state = active.lock().unwrap();
                if !state.alive(&requester) {
                    return Err(DENY);
                }
                let host = state
                    .host_id()
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                (state.memory_path(), host)
            };
            Ok(memory
                .apply(path, &host)
                .unwrap_or_else(|err| json!({"error":safe_error(&err.to_string())})))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
        if !app.state.lock().unwrap().alive(&id) {
            return Err(DENY);
        }
        return Ok(Json(data));
    }
    let behavior = serde_json::from_str::<BehaviorAction>(text).ok();
    let request = if behavior.is_some() {
        None
    } else {
        let request: Request = serde_json::from_str(text).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !matches!(
            &request,
            Request::ReadRows
                | Request::WorkspacePreview { .. }
                | Request::WorktreeHooks { .. }
                | Request::ReadAdvanced
                | Request::SaveAdvanced { .. }
                | Request::Edit { .. }
                | Request::EditKey { .. }
                | Request::ImportKeys { .. }
                | Request::Models
                | Request::ProviderModels { .. }
                | Request::TestProvider { .. }
                | Request::DiscoverProviderModels { .. }
                | Request::ProbeProvider { .. }
        ) {
            return Err(DENY);
        }
        Some(request)
    };
    let slot = HELPERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let active = app.state.clone();
    let requester = id.clone();
    let data = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if !active.lock().unwrap().alive(&requester) {
            return Err(DENY);
        }
        let data = match behavior {
            Some(BehaviorAction::ReadBehavior) => ox_desk_core::desktop_behavior::read()
                .and_then(|v| serde_json::to_value(v).map_err(std::io::Error::from))
                .map_err(|e| e.to_string()),
            Some(BehaviorAction::SaveBehavior { revision, behavior }) => {
                ox_desk_core::desktop_behavior::write(&revision, behavior)
                    .and_then(|v| serde_json::to_value(v).map_err(std::io::Error::from))
                    .map_err(|e| e.to_string())
            }
            None => helper(request.expect("typed helper request")),
        };
        Ok(data.unwrap_or_else(|e| json!({"error":safe_error(&e)})))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    if !app.state.lock().unwrap().alive(&id) {
        return Err(DENY);
    }
    Ok(Json(data))
}

pub(super) fn binary() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("OX_TEST_SETTINGS_OX") {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            return Ok(p);
        }
    }
    std::env::current_exe()
        .map(|path| path.with_file_name("ox"))
        .map_err(|e| e.to_string())
}

fn helper(request: Request) -> Result<Value, String> {
    let companion = binary()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let encode = |result: serde_json::Result<Value>| {
        result.map_err(|_| "Incompatible settings response".to_owned())
    };
    match request {
        Request::WorkspacePreview { .. } => {
            let status: protocol::workspace_preview::Status =
                ox::request(&companion, &path, request)?;
            encode(serde_json::to_value(status))
        }
        Request::WorktreeHooks { .. } => {
            let status: protocol::worktree_hooks::Status = ox::request(&companion, &path, request)?;
            encode(serde_json::to_value(status))
        }
        Request::ReadRows => encode(serde_json::to_value(ox::snapshot(&companion, &path)?)),
        Request::ReadAdvanced => {
            let mut docs: Vec<protocol::Document> = ox::request(&companion, &path, request)?;
            // Malformed favorites can contain arbitrary text; the native Favorites form repairs
            // them using the same file revision without disclosing that content to the phone.
            docs.retain(|d| {
                !d.id.contains("favorites") || serde_json::from_str::<Vec<String>>(&d.text).is_ok()
            });
            encode(serde_json::to_value(docs))
        }
        Request::Edit { .. }
        | Request::EditKey { .. }
        | Request::ImportKeys { .. }
        | Request::SaveAdvanced { .. } => {
            let result: protocol::model::Outcome = ox::request(&companion, &path, request)?;
            encode(serde_json::to_value(result))
        }
        Request::Models
        | Request::ProviderModels { .. }
        | Request::DiscoverProviderModels { .. } => {
            let models: Vec<String> = ox::request(&companion, &path, request)?;
            Ok(json!(models))
        }
        Request::TestProvider { .. } => {
            let count: usize = ox::request(&companion, &path, request)?;
            Ok(json!(count))
        }
        Request::ProbeProvider { .. } => {
            let result: protocol::model::ProbeResult = ox::request(&companion, &path, request)?;
            encode(serde_json::to_value(result))
        }
        _ => Err("Unsupported settings operation".into()),
    }
}

pub(super) fn safe_error(message: &str) -> String {
    // Preserve real validation/TOML/provider diagnostics while redacting any
    // credentials or secret material before crossing the device boundary.
    let redacted = ox_desk_core::error_report::redact(message);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return "The host could not apply this request. Review the settings and try again.".into();
    }
    let mut out: String = trimmed.chars().take(500).collect();
    if trimmed.chars().count() > 500 {
        out.push('…');
    }
    out
}

/// Answer one native push action with the fixed four-value status object.
///
/// The caller's paired id comes from the authenticated request, never from
/// the body, and the service only ever writes that device's record. No reply
/// carries a routing token, installation id, generation or error text.
async fn apply_native_push(
    app: &App,
    id: &str,
    action: NativePush,
) -> Result<Json<Value>, ErrCode> {
    if matches!(
        action,
        NativePush::Status { routing_hint_version: Some(version) } if version != 1
    ) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let Some(service) = app.push_relay.clone() else {
        return Ok(Json(json!({"status": "not_configured"})));
    };
    let (status, hint, fcm_actions) = match action {
        NativePush::Status {
            routing_hint_version: None,
        } => (service.status(id).await, None, None),
        NativePush::Status {
            routing_hint_version: Some(_),
        } => service.status_with_hint(id).await,
        NativePush::Enable {
            provider,
            routing_token,
            approval_actions,
        } => {
            let token = crate::push_relay::RoutingToken::new(&routing_token)
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            let status = if approval_actions {
                if provider != crate::push_relay::Provider::Fcm {
                    return Err(StatusCode::BAD_REQUEST);
                }
                if !fcm_actions_supported(&service).await? {
                    return Ok(Json(json!({"status": "not_configured"})));
                }
                service
                    .enable_with_approval_actions(id, provider, token, true)
                    .await
            } else {
                service.enable(id, provider, token).await
            }
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            (status, None, None)
        }
        NativePush::Disable => {
            let status = service
                .disable(id)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            (status, None, None)
        }
        NativePush::FcmActionMode(enabled) => {
            if enabled && !fcm_actions_supported(&service).await? {
                return Err(StatusCode::UNPROCESSABLE_ENTITY);
            }
            service
                .set_fcm_approval_actions(id, enabled)
                .await
                .map_err(|error| {
                    use crate::push_relay::enrollment::Error;
                    match error {
                        Error::NotEnrolled | Error::NotAllowed => StatusCode::CONFLICT,
                        _ => StatusCode::INTERNAL_SERVER_ERROR,
                    }
                })?;
            service.status_with_hint(id).await
        }
        NativePush::SessionAlerts { .. } => {
            unreachable!("session alerts have their own settings action")
        }
    };
    // The pairing may have expired or been removed while the file work or
    // status read ran. Do not confirm anything to a device that is no longer
    // a live paired phone; the background pass will revoke it.
    {
        let state = app.state.lock().unwrap();
        if !state.alive(id) || state.device_class(id) != Some(crate::admin::DeviceClass::Phone) {
            return Err(DENY);
        }
    }
    let mut reply = match hint {
        Some(hint) => json!({"status": status.as_str(), "routing_hint": hint}),
        None => json!({"status": status.as_str()}),
    };
    if let Some(enabled) = fcm_actions {
        reply["fcm_approval_actions"] = json!(enabled);
    }
    Ok(Json(reply))
}

/// Read or change one authenticated phone's typed session-alert opt-in.
///
/// The stored `enabled` value is the only thing saved. The `support` value is
/// whether this phone could enable it right now: a confirmed, current FCM
/// enrollment and the configured credentialed relay's exact session-alert
/// capability, read with the same request and parser as a real send. No reply
/// ever carries a provider identifier, relay origin or error text, and a
/// stateless worker is never probed.
///
/// An explicit disable is a local opt-out and is saved before any relay
/// question, so it stands even when the relay is unreachable. The reply still
/// carries the freshly checked capability, so a healthy relay keeps the
/// control visible and off. An enable is refused while unsupported. Every
/// reply reads the stored value after the asynchronous capability read and
/// the live-pairing check, and every write rechecks the pairing under its own
/// lock.
async fn apply_native_fcm_session_alerts(
    app: &App,
    id: &str,
    enabled: Option<bool>,
) -> Result<Json<Value>, ErrCode> {
    // The dispatch above has already refused a caller that is not a live
    // paired phone.
    let service = app.push_relay.clone();
    // Persist an explicit opt-out before asking the relay, so the local
    // opt-out stands however the probe turns out.
    if enabled == Some(false) {
        fcm_session_alerts(app, id, Some(false)).await?;
    }
    let support = match service {
        Some(service) => service.supports_fcm_session_alerts(id).await,
        None => false,
    };
    // Read the stored value after the probe and the pairing check, so the
    // reply cannot carry a snapshot from before either. This helper rechecks
    // that the caller is still a live paired phone under its own lock, so a
    // pairing removed during the await is never written or answered.
    let stored = fcm_session_alerts(app, id, None).await?;
    if enabled == Some(true) {
        if !support {
            return Ok(Json(json!({"support": false, "enabled": stored})));
        }
        let stored = fcm_session_alerts(app, id, Some(true)).await?;
        return Ok(Json(json!({"support": true, "enabled": stored})));
    }
    Ok(Json(json!({"support": support, "enabled": stored})))
}

/// Read or change one live phone's stored session-alert opt-in without holding
/// `app.state`'s mutex across disk `fsync`.
async fn fcm_session_alerts(app: &App, id: &str, enabled: Option<bool>) -> Result<bool, ErrCode> {
    let id = id.to_owned();
    let change = enabled.map(|value| crate::push::PreferenceEdit {
        event: crate::push::Preference::FcmSessionAlerts,
        value,
    });
    super::run_state_disk(
        app,
        move |state| {
            if !state.alive(&id)
                || state.device_class(&id) != Some(crate::admin::DeviceClass::Phone)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "The session alert opt-in is for a paired phone",
                ));
            }
            state.prepare_push_preferences(&id, change)
        },
        |state, _| state.signal(),
    )
    .await
    .map(|state| state.preferences.stored_fcm_session_alerts())
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            DENY
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    })
}

async fn fcm_actions_supported(
    service: &crate::push_relay::service::Service,
) -> Result<bool, ErrCode> {
    let Some(relay) = service.relay().await else {
        return Ok(false);
    };
    relay
        .supports_fcm_approval_actions()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    use ox_memory::{Kind, MemoryStore, NewMemory, Scope, Sensitivity};

    #[test]
    fn paired_memory_includes_local_only_and_isolates_other_projects_when_scoped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("memory.json");
        let project = tmp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let store = MemoryStore::open(&path);
        for (scope, sensitivity, text) in [
            (Scope::Global, Sensitivity::LocalOnly, "Local-only fixture"),
            (
                Scope::Project("different-project".into()),
                Sensitivity::Public,
                "Other project fixture",
            ),
            (Scope::Global, Sensitivity::Private, "Shared fixture"),
        ] {
            store
                .upsert(NewMemory {
                    id: None,
                    scope,
                    kind: Kind::Fact,
                    sensitivity,
                    text: text.into(),
                    tags: Vec::new(),
                    pin: false,
                    source_host: "fixture".into(),
                })
                .unwrap();
        }
        let result = MemoryAction::Add {
            project: Some(project.clone()),
            text: "Use the staging API".into(),
            scope: None,
            kind: None,
            sensitivity: None,
            pin: false,
            tags: Vec::new(),
            applies_to_capability: None,
            source_run: None,
        }
        .apply(path.clone(), "fixture")
        .unwrap();
        let entries = result["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert!(
            entries
                .iter()
                .any(|entry| entry["text"] == "Local-only fixture"
                    && entry["sensitivity"] == "local_only")
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry["text"] == "Shared fixture")
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry["text"] == "Use the staging API" && entry["scope"] == "project")
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry["text"] == "Other project fixture")
        );
        assert_eq!(
            MemoryAction::Read {
                project: Some(project)
            }
            .apply(path.clone(), "fixture")
            .unwrap(),
            result
        );
        // Host-wide library read (`project: None`) returns every active entry on the host.
        let all = MemoryAction::Read { project: None }
            .apply(path, "fixture")
            .unwrap();
        assert_eq!(all["entries"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn paired_memory_supports_full_crud_across_scopes_kinds_and_sensitivities() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("memory.json");
        let project = tmp.path().join("project");
        let copy = tmp.path().join("copy");
        let other = tmp.path().join("other");
        for checkout in [&project, &copy] {
            std::fs::create_dir_all(checkout.join(".git")).unwrap();
            std::fs::write(
                checkout.join(".git/config"),
                "[remote \"origin\"]\nurl = https://git.example/repo.git\n",
            )
            .unwrap();
        }
        std::fs::create_dir(&other).unwrap();
        let scope = Scope::Project(ox_memory::canonical_project_id(&project));
        let store = MemoryStore::open(&path);
        let mut visible_entries = Vec::new();
        for (scope, kind, sensitivity, source, text) in [
            (
                Scope::Global,
                Kind::Preference,
                Sensitivity::Private,
                "local",
                "Global",
            ),
            (
                Scope::Host("local".into()),
                Kind::Fact,
                Sensitivity::LocalOnly,
                "local",
                "This host local-only",
            ),
            (
                scope.clone(),
                Kind::Fact,
                Sensitivity::Public,
                "remote",
                "Synced project fact",
            ),
        ] {
            visible_entries.push(
                store
                    .upsert(NewMemory {
                        id: None,
                        scope,
                        kind,
                        sensitivity,
                        text: text.into(),
                        tags: vec!["fixture-tag".into()],
                        pin: false,
                        source_host: source.into(),
                    })
                    .unwrap()
                    .entry()
                    .clone(),
            );
        }
        let other_entry = store
            .upsert(NewMemory {
                id: None,
                scope: Scope::Project(ox_memory::canonical_project_id(&other)),
                kind: Kind::Preference,
                sensitivity: Sensitivity::Private,
                text: "Other project".into(),
                tags: Vec::new(),
                pin: false,
                source_host: "local".into(),
            })
            .unwrap()
            .entry()
            .clone();

        // Add with explicit scope/kind/sensitivity/pin.
        let added = MemoryAction::Add {
            project: Some(project.clone()),
            text: "Local project preference".into(),
            scope: Some("project".into()),
            kind: Some(Kind::Preference),
            sensitivity: Some(Sensitivity::LocalOnly),
            pin: true,
            tags: vec!["workflow".into()],
            applies_to_capability: None,
            source_run: None,
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert!(added.get("status").is_none());
        let rows = added["entries"].as_array().unwrap();
        let added_row = rows
            .iter()
            .find(|row| row["text"] == "Local project preference")
            .unwrap();
        assert_eq!(added_row["pinned"], true);
        assert_eq!(added_row["sensitivity"], "local_only");
        let id = added_row["edit"]["id"].as_str().unwrap().to_owned();
        let seq = added_row["edit"]["seq"].as_u64().unwrap();

        // Every visible entry (global, host, project, local_only, fact, synced) is editable.
        for entry in &visible_entries {
            let edited = MemoryAction::Edit {
                project: Some(project.clone()),
                id: entry.id.clone(),
                expected_seq: entry.seq,
                text: format!("{} edited", entry.text),
            }
            .apply(path.clone(), "local")
            .unwrap();
            assert_eq!(edited["status"], "saved");
        }

        // Another project's entry cannot be edited from this project scope.
        let other_edit = MemoryAction::Edit {
            project: Some(project.clone()),
            id: other_entry.id.clone(),
            expected_seq: other_entry.seq,
            text: "Should not change".into(),
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert_eq!(other_edit["status"], "unavailable");

        // Canonical git-remote sibling checkout edits the same project entry.
        let saved = MemoryAction::Edit {
            project: Some(copy),
            id: id.clone(),
            expected_seq: seq,
            text: "Updated project preference".into(),
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert_eq!(saved["status"], "saved");
        let updated = saved["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(updated["text"], "Updated project preference");
        let next_seq = updated["seq"].as_u64().unwrap();
        assert!(next_seq > seq);

        // Stale seq is rejected.
        let stale = MemoryAction::Edit {
            project: Some(project.clone()),
            id: id.clone(),
            expected_seq: seq,
            text: "Stale write".into(),
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert_eq!(stale["status"], "stale");

        // Pin / unpin works remotely.
        let unpinned = MemoryAction::Pin {
            project: Some(project.clone()),
            id: id.clone(),
            pin: false,
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert_eq!(unpinned["status"], "saved");
        assert!(
            unpinned["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == id && row["pinned"] == false)
        );

        // Forget deletes remotely.
        let forgotten = MemoryAction::Forget {
            project: Some(project.clone()),
            id: id.clone(),
        }
        .apply(path.clone(), "local")
        .unwrap();
        assert_eq!(forgotten["status"], "deleted");
        assert!(
            !forgotten["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == id)
        );
    }

    #[test]
    fn safe_error_preserves_diagnostics_while_redacting_secrets() {
        let raw = "TOML parse error at line 4: invalid model name; Authorization: Bearer secret-token-12345; api_key=sk-proj-fake0123456789";
        let sanitized = safe_error(raw);
        assert!(sanitized.contains("TOML parse error at line 4: invalid model name"));
        assert!(sanitized.contains("[redacted]"));
        assert!(!sanitized.contains("secret-token-12345"));
        assert!(!sanitized.contains("sk-proj-fake0123456789"));
        assert!(!safe_error("   ").is_empty());
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;
    use crate::state::Purpose;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    use ox_desk_core::host_protocol::{Client, Cursor, Server, VERSION};
    use p256::{
        ecdsa::{Signature, SigningKey, signature::Signer},
        elliptic_curve::rand_core::OsRng,
    };
    use sha2::{Digest, Sha256};
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };
    use tokio::{io::BufReader, net::UnixListener, sync::Semaphore};

    fn origin() -> String {
        format!("iroh://{}", "e".repeat(64))
    }

    fn sign(key: &SigningKey, message: &str) -> String {
        let signature: Signature = key.sign(message.as_bytes());
        B64.encode(signature.to_bytes())
    }

    fn public(key: &SigningKey) -> String {
        B64.encode(key.verifying_key().to_encoded_point(false).as_bytes())
    }

    fn pair(
        state: &mut crate::state::State,
        key: &SigningKey,
        label: &str,
        class: crate::admin::DeviceClass,
    ) -> (String, String) {
        let invite = state.invite(crate::admin::Grants::DEVICE).unwrap();
        let code = invite.url.split_once("#pair=").unwrap().1;
        let cookie = state
            .pair(code, &public(key), &sign(key, code), label, class)
            .unwrap();
        let id = state.identity(&cookie).unwrap();
        (id, cookie)
    }

    fn app(dir: &Path, host: PathBuf) -> App {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut state = crate::state::State::load(dir).unwrap();
        state.set_iroh(Some(origin())).unwrap();
        App {
            jobs: None,
            moves: None,
            state: Arc::new(Mutex::new(state)),
            host: Arc::new(host),
            slots: Arc::new(Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        }
    }

    fn headers(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            format!("__Host-ox-device={cookie}").parse().unwrap(),
        );
        headers
    }

    fn signed(app: &App, id: &str, key: &SigningKey, request: &str) -> Envelope {
        let nonce = app
            .state
            .lock()
            .unwrap()
            .challenge(id, Purpose::Settings, None)
            .unwrap();
        let digest = B64.encode(Sha256::digest(request.as_bytes()));
        Envelope {
            proof: Proof {
                nonce: nonce.clone(),
                signature: sign(key, &format!("{nonce}.{digest}")),
            },
            request: request.to_owned().into(),
        }
    }

    fn reference() -> String {
        crate::approval_ref::ask_ref(&"0a".repeat(16)).unwrap()
    }

    async fn call(app: App, cookie: &str, envelope: Envelope) -> Result<Json<Value>, StatusCode> {
        settings_request(&app, &headers(cookie), Ok(Json(envelope))).await
    }

    /// The whole endpoint, with the next-nonce header when `next`.
    async fn exchange(app: &App, cookie: &str, envelope: Envelope, next: bool) -> Response {
        let mut headers = headers(cookie);
        if next {
            headers.insert(NEXT_NONCE_HEADER, HeaderValue::from_static("1"));
        }
        settings(Extract(app.clone()), None, headers, Ok(Json(envelope))).await
    }

    fn proof_over(key: &SigningKey, nonce: &str, request: &str) -> Envelope {
        let digest = B64.encode(Sha256::digest(request.as_bytes()));
        Envelope {
            proof: Proof {
                nonce: nonce.to_owned(),
                signature: sign(key, &format!("{nonce}.{digest}")),
            },
            request: request.to_owned().into(),
        }
    }

    /// A reply can carry the next settings nonce, so the next request skips the
    /// challenge. It is the nonce `/api/challenge` would give: used once, for
    /// settings only, bound by the signature to the request it carries.
    #[tokio::test]
    async fn a_settings_reply_carries_a_single_use_next_nonce_to_a_client_that_asks() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("host.sock"));
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = pair(
            &mut app.state.lock().unwrap(),
            &key,
            "Phone",
            crate::admin::DeviceClass::Phone,
        );
        let request = json!({"action": "confirm_terminal_start"}).to_string();
        // A client that does not ask gets no nonce.
        let plain = exchange(&app, &cookie, signed(&app, &id, &key, &request), false).await;
        assert_eq!(plain.status(), StatusCode::OK);
        assert!(!plain.headers().contains_key(NEXT_NONCE_HEADER));
        // One that asks gets one, and it signs the next request.
        let first = exchange(&app, &cookie, signed(&app, &id, &key, &request), true).await;
        assert_eq!(first.status(), StatusCode::OK);
        let next = first.headers()[NEXT_NONCE_HEADER]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(next.len(), 43);
        let second = exchange(&app, &cookie, proof_over(&key, &next, &request), true).await;
        assert_eq!(second.status(), StatusCode::OK);
        assert_ne!(second.headers()[NEXT_NONCE_HEADER], next.as_str());
        // Used once: the same proof again is refused, and marked stale because
        // the host no longer holds that nonce, so nothing ran.
        let replay = exchange(&app, &cookie, proof_over(&key, &next, &request), true).await;
        assert_eq!(replay.status(), DENY);
        assert_eq!(replay.headers()[STALE_NONCE_HEADER], "1");
        assert!(!replay.headers().contains_key(NEXT_NONCE_HEADER));
        // A next nonce is bound to the text it is signed for.
        let held = second.headers()[NEXT_NONCE_HEADER]
            .to_str()
            .unwrap()
            .to_owned();
        let mut tampered = proof_over(&key, &held, &request);
        tampered.request = json!({"action": "confirm_terminal_start", "enabled": false})
            .to_string()
            .into();
        let refused = exchange(&app, &cookie, tampered, true).await;
        assert_eq!(refused.status(), DENY);
        // The host held that nonce, so this refusal is not marked stale.
        assert!(!refused.headers().contains_key(STALE_NONCE_HEADER));
        // A next nonce is a settings challenge, not a terminal or session one.
        let mut state = app.state.lock().unwrap();
        let third = state.challenge(&id, Purpose::Settings, None).unwrap();
        assert!(!state.prove(&id, Purpose::Connect, &third, &sign(&key, &third)));
        // Revoking the device drops every nonce it was given.
        let spare = state.challenge(&id, Purpose::Settings, None).unwrap();
        state.revoke(&id).unwrap();
        assert!(!state.holds_challenge(&spare));
    }

    /// A paired phone reads the host's relay and chooses the OX relay or the
    /// public ones with a signed request; an own relay is set on the host.
    #[tokio::test]
    async fn a_phone_reads_and_chooses_the_hosts_relay() {
        use crate::relay::{Choice, OX_RELAY, Status};
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("host.sock"));
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = pair(
            &mut app.state.lock().unwrap(),
            &key,
            "Phone",
            crate::admin::DeviceClass::Phone,
        );
        let ask = |request: Value| {
            let app = app.clone();
            let envelope = signed(&app, &id, &key, &request.to_string());
            let cookie = cookie.clone();
            async move { call(app, &cookie, envelope).await }
        };
        let read: Status =
            serde_json::from_value(ask(json!({"action": "host_relay"})).await.unwrap().0).unwrap();
        assert_eq!(read.choice, Some(Choice::Ox));
        assert_eq!(read.url.as_deref(), Some(OX_RELAY));
        let chosen = ask(json!({"action": "host_relay", "choice": "public"}))
            .await
            .unwrap()
            .0;
        assert_eq!(chosen, json!({"choice": "public"}));
        // An own relay needs its token, set on the host first.
        assert_eq!(
            ask(json!({"action": "host_relay", "choice": "own"}))
                .await
                .unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        let unchanged: Status =
            serde_json::from_value(ask(json!({"action": "host_relay"})).await.unwrap().0).unwrap();
        assert_eq!(unchanged.choice, Some(Choice::Public));
        // A choice this host does not know changes nothing.
        let _ = ask(json!({"action": "host_relay", "choice": "satellite"})).await;
        assert_eq!(
            crate::relay::Setting::load(dir.path()).unwrap(),
            crate::relay::Setting::Public
        );
        let chosen = ask(json!({"action": "host_relay", "choice": "ox"}))
            .await
            .unwrap()
            .0;
        assert_eq!(chosen["choice"], "ox");
        assert_eq!(
            crate::relay::Setting::load(dir.path()).unwrap(),
            crate::relay::Setting::Ox
        );
        // A paired operator device can configure an own relay via `edit: Set`.
        let set_own = ask(json!({
            "action": "host_relay",
            "edit": {
                "action": "set",
                "url": "https://relay.example.test",
                "gate": "https://relay.example.test",
                "token": "operator-secret-token"
            }
        }))
        .await
        .unwrap()
        .0;
        assert_eq!(set_own["choice"], "own");
        assert_eq!(set_own["url"], "https://relay.example.test");
        assert!(
            !set_own.to_string().contains("operator-secret-token"),
            "relay status must never echo operator token"
        );
    }

    #[tokio::test]
    async fn a_paired_phone_reads_host_service_and_revoked_or_worker_device_is_denied() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("host-id"),
            "00000000-0000-0000-0000-000000000002",
        )
        .unwrap();
        let app = app(dir.path(), dir.path().join("host.sock"));
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = pair(
            &mut app.state.lock().unwrap(),
            &key,
            "Phone",
            crate::admin::DeviceClass::Phone,
        );
        let read_req = crate::host_service::request(None);
        let envelope = signed(&app, &id, &key, &read_req.to_string());
        let reply = call(app.clone(), &cookie, envelope).await.unwrap().0;
        let status: crate::host_service::Status = serde_json::from_value(reply).unwrap();
        assert!(matches!(
            status.manager.as_deref(),
            Some("systemd" | "launchd")
        ));

        // Sign a valid challenge before revoking so the revocation itself is what denies it.
        let valid_before_revoke = signed(&app, &id, &key, &read_req.to_string());
        app.state.lock().unwrap().revoke(&id).unwrap();
        assert_eq!(
            call(app.clone(), &cookie, valid_before_revoke)
                .await
                .unwrap_err(),
            StatusCode::FORBIDDEN
        );

        // A linked worker host cannot call /api/settings at all.
        let worker_key = SigningKey::random(&mut OsRng);
        let worker_cookie = {
            let mut state = app.state.lock().unwrap();
            let invite = state.invite(crate::admin::WORKER_HOST).unwrap();
            let code = invite.url.split_once("#pair=").unwrap().1;
            let source = "00000000-0000-0000-0000-000000000001";
            state
                .pair(
                    code,
                    &public(&worker_key),
                    &sign(&worker_key, &format!("{code}.host.{source}")),
                    "Worker host",
                    crate::state::Enrollment {
                        class: crate::admin::DeviceClass::Host,
                        client: Default::default(),
                        source: Some(source),
                    },
                )
                .unwrap()
        };
        let worker_env = Envelope {
            proof: Proof {
                nonce: "unused".into(),
                signature: "unused".into(),
            },
            request: read_req.to_string().into(),
        };
        assert_eq!(
            call(app, &worker_cookie, worker_env).await.unwrap_err(),
            StatusCode::FORBIDDEN
        );
    }

    /// Every paired device sees every device, whatever login an older
    /// release recorded for it, and learns of pairings dropped because they
    /// were made through Tailscale.
    #[tokio::test]
    async fn devices_lists_every_pairing_and_the_dropped_tailscale_ones() {
        use crate::admin::DeviceClass;
        use std::os::unix::fs::OpenOptionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let legacy = json!({"port": 48162, "devices": {"old": {
            "device": {"class": "phone", "id": "old", "label": "Old phone",
                "login": "me@example.test", "last_used": now},
            "token_hash": "unused", "key": "unused"}}});
        std::io::Write::write_all(
            &mut std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.path().join("remote.json"))
                .unwrap(),
            legacy.to_string().as_bytes(),
        )
        .unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let request = r#"{"action":"devices"}"#;
        let desktop_key = SigningKey::random(&mut OsRng);
        let (desktop, desktop_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &desktop_key,
            "Desktop",
            DeviceClass::Desktop,
        );
        let reply = call(
            app.clone(),
            &desktop_cookie,
            signed(&app, &desktop, &desktop_key, request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["origin"], origin().as_str());
        assert_eq!(reply["devices"].as_array().unwrap().len(), 1);
        assert_eq!(reply["legacy_tailscale"][0]["label"], "Old phone");
        assert_eq!(reply["legacy_tailscale"][0]["class"], "phone");
        assert_eq!(reply["legacy_tailscale_help"], crate::LEGACY_TAILSCALE_HELP);
        // Pairing a phone again replaces the dropped Tailscale phone.
        let phone_key = SigningKey::random(&mut OsRng);
        let (phone, phone_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &phone_key,
            "Phone",
            DeviceClass::Phone,
        );
        let reply = call(
            app.clone(),
            &phone_cookie,
            signed(&app, &phone, &phone_key, request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["self"], phone.as_str());
        let mut ids: Vec<_> = reply["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        let mut expected = vec![phone, desktop];
        expected.sort();
        assert_eq!(ids, expected);
        assert_eq!(reply["legacy_tailscale"], json!([]));
        assert_eq!(reply["legacy_tailscale_help"], json!(null));
    }

    #[tokio::test]
    async fn dismissing_a_legacy_pairing_keeps_other_notes_with_the_same_label() {
        let dir = tempfile::tempdir().unwrap();
        let dropped_at = crate::devices::now() - 600;
        let old_disk = json!({"devices": {}, "legacy_tailscale": [
            {"label":"Old phone", "class":"phone", "dropped_at":dropped_at},
            {"label":"Old phone", "class":"phone", "dropped_at":dropped_at}
        ]});
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join("remote.json"))
            .unwrap()
            .write_all(old_disk.to_string().as_bytes())
            .unwrap();
        let path = dir.path().join("missing.sock");
        let host = app(dir.path(), path.clone());
        let key = SigningKey::random(&mut OsRng);
        let (desktop, cookie) = pair(
            &mut host.state.lock().unwrap(),
            &key,
            "Desktop",
            crate::admin::DeviceClass::Desktop,
        );
        let notes = host.state.lock().unwrap().reply(None).legacy_tailscale;
        assert_ne!(notes[0].id, notes[1].id);
        assert_eq!(notes[0].dropped_at, dropped_at);
        let request = json!({"action":"dismiss_legacy_pairing","id":notes[0].id}).to_string();
        let reply = call(
            host.clone(),
            &cookie,
            signed(&host, &desktop, &key, &request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["status"], "applied");
        drop(host);
        let reopened = app(dir.path(), path);
        assert_eq!(
            reopened.state.lock().unwrap().reply(None).legacy_tailscale,
            notes[1..]
        );
    }

    #[tokio::test]
    async fn approval_action_opt_in_requires_the_phones_signed_request() {
        use crate::admin::DeviceClass;

        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let phone_key = SigningKey::random(&mut OsRng);
        let desktop_key = SigningKey::random(&mut OsRng);
        let ((phone, phone_cookie), (desktop, desktop_cookie)) = {
            let mut state = app.state.lock().unwrap();
            (
                pair(&mut state, &phone_key, "Phone", DeviceClass::Phone),
                pair(&mut state, &desktop_key, "Desktop", DeviceClass::Desktop),
            )
        };
        let read = r#"{"action":"native_push_approval_actions"}"#;
        let enable = r#"{"action":"native_push_approval_actions","enabled":true}"#;
        let mut tampered = signed(&app, &phone, &phone_key, read);
        tampered.request = enable.to_owned().into();
        assert_eq!(
            call(app.clone(), &phone_cookie, tampered)
                .await
                .unwrap_err(),
            DENY
        );
        assert_eq!(
            call(
                app.clone(),
                &desktop_cookie,
                signed(&app, &desktop, &desktop_key, enable)
            )
            .await
            .unwrap_err(),
            DENY
        );
        for (request, enabled) in [(read, false), (enable, true), (read, true)] {
            let reply = call(
                app.clone(),
                &phone_cookie,
                signed(&app, &phone, &phone_key, request),
            )
            .await
            .unwrap();
            assert_eq!(reply.0, json!({ "enabled": enabled }));
        }
    }

    #[tokio::test]
    async fn approval_action_support_follows_the_configured_relay() {
        use crate::admin::DeviceClass;
        use crate::push_service::{DEFAULT_ORIGIN, Edit, PushService};

        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let key = SigningKey::random(&mut OsRng);
        let (phone, cookie) = pair(
            &mut app.state.lock().unwrap(),
            &key,
            "Phone",
            DeviceClass::Phone,
        );
        let ask = |request: &str| signed(&app, &phone, &key, request);
        let read = r#"{"action":"native_push_approval_actions","include_support":true}"#;
        let enable =
            r#"{"action":"native_push_approval_actions","enabled":true,"include_support":true}"#;
        let disable =
            r#"{"action":"native_push_approval_actions","enabled":false,"include_support":true}"#;
        let set_push = |change: &dyn Fn(&mut PushService)| {
            let state = app.state.lock().unwrap();
            let before = state.push_service(None).unwrap();
            let mut after = before.clone();
            change(&mut after);
            state.push_service(Some(Edit { before, after })).unwrap();
        };

        // The built-in service is the verified path: it advertises support and
        // stores an enable.
        assert_eq!(
            call(app.clone(), &cookie, ask(read)).await.unwrap().0,
            json!({"enabled": false, "support": true})
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(enable)).await.unwrap().0,
            json!({"enabled": true, "support": true})
        );

        // A disabled service advertises nothing, but stays changeable.
        set_push(&|service| service.enabled = false);
        assert_eq!(
            call(app.clone(), &cookie, ask(read)).await.unwrap().0,
            json!({"enabled": true, "support": false})
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(disable)).await.unwrap().0,
            json!({"enabled": false, "support": false})
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(enable)).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );

        // A custom stateless relay is not verified; an enable is refused
        // before it reaches the device record.
        set_push(&|service| {
            service.enabled = true;
            service.origin = "https://push.example".into();
        });
        assert_eq!(
            call(app.clone(), &cookie, ask(enable)).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(read)).await.unwrap().0,
            json!({"enabled": false, "support": false})
        );

        // A relay with a host credential is another alert path.
        let path = dir.path().join(crate::push_relay::host_config::FILE_NAME);
        std::fs::write(
            &path,
            format!(
                r#"{{"origin":"https://relay.example","credential":"{}"}}"#,
                "A".repeat(43)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            call(app.clone(), &cookie, ask(read)).await.unwrap().0,
            json!({"enabled": false, "support": false})
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(enable)).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );

        // Back on the built-in service, support and the opt-in return.
        set_push(&|service| service.origin = DEFAULT_ORIGIN.into());
        assert_eq!(
            call(app.clone(), &cookie, ask(read)).await.unwrap().0,
            json!({"enabled": false, "support": true})
        );
        assert_eq!(
            call(app.clone(), &cookie, ask(enable)).await.unwrap().0,
            json!({"enabled": true, "support": true})
        );

        // A malformed capability field is refused by the request shape.
        assert_eq!(
            call(
                app.clone(),
                &cookie,
                ask(r#"{"action":"native_push_approval_actions","include_support":"yes"}"#)
            )
            .await
            .unwrap_err(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn project_memory_edit_requires_the_signature_for_the_exact_request() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let key = SigningKey::random(&mut OsRng);
        let host = "d956d815-5a3d-46f1-bd82-952ef08ed5f8";
        std::fs::write(dir.path().join("host-id"), host).unwrap();
        let (device, cookie) = pair(
            &mut app.state.lock().unwrap(),
            &key,
            "Phone",
            crate::admin::DeviceClass::Phone,
        );
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = app.state.lock().unwrap().memory_path();
        let signed_request = |request: Value| signed(&app, &device, &key, &request.to_string());
        let add = json!({"action":"add_project_memory", "project":project, "text":"Initial note"});
        let seeded = call(app.clone(), &cookie, signed_request(add))
            .await
            .unwrap()
            .0;
        let read = json!({"action":"read_project_memory", "project":project});
        assert_eq!(
            call(app.clone(), &cookie, signed_request(read))
                .await
                .unwrap()
                .0,
            seeded,
        );
        let target = &seeded["entries"][0]["edit"];
        let request = json!({"action":"edit_project_memory", "project":project, "id":target["id"], "expected_seq":target["seq"], "text":"Signed edit"});
        let mut tampered = signed_request(request.clone());
        let mut altered = request.clone();
        altered["text"] = "Unapproved edit".into();
        tampered.request = altered.to_string().into();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            call(app.clone(), &cookie, tampered).await.unwrap_err(),
            DENY
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
        let reply = call(app.clone(), &cookie, signed_request(request))
            .await
            .unwrap()
            .0;
        assert_eq!(reply["status"], "saved");
        assert_eq!(reply["entries"][0]["text"], "Signed edit");
    }

    #[tokio::test]
    async fn only_a_phone_may_look_up_a_tapped_approval() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let phone_key = SigningKey::random(&mut OsRng);
        let desktop_key = SigningKey::random(&mut OsRng);
        let (phone, phone_cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(
                &mut state,
                &phone_key,
                "Phone",
                crate::admin::DeviceClass::Phone,
            )
        };
        let (desktop, desktop_cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(
                &mut state,
                &desktop_key,
                "Desktop",
                crate::admin::DeviceClass::Desktop,
            )
        };
        let request = json!({"action":"lookup_approval","reference":reference()}).to_string();
        assert_eq!(
            call(
                app.clone(),
                &desktop_cookie,
                signed(&app, &desktop, &desktop_key, &request),
            )
            .await
            .unwrap_err(),
            DENY
        );
        // The phone gets past the class check; this host is offline, so it gets
        // the one fixed error rather than a transport detail.
        let reply = call(
            app.clone(),
            &phone_cookie,
            signed(&app, &phone, &phone_key, &request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["error"], super::super::approval_lookup::OFFLINE);
    }

    #[tokio::test]
    async fn a_malformed_reference_is_rejected_and_no_reference_reaches_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let request = r#"{"action":"lookup_approval","reference":"not-a-reference"}"#;
        assert_eq!(
            call(app.clone(), &cookie, signed(&app, &id, &key, request),)
                .await
                .unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        // A valid reference on an offline host produces a fixed message that
        // does not repeat the reference.
        let reference = reference();
        let request = json!({"action":"lookup_approval","reference":reference}).to_string();
        let reply = call(app.clone(), &cookie, signed(&app, &id, &key, &request))
            .await
            .unwrap()
            .0;
        let message = reply["error"].as_str().unwrap();
        assert_eq!(message, super::super::approval_lookup::OFFLINE);
        assert!(!message.contains(&reference));
    }

    #[tokio::test]
    async fn session_alert_lookup_requires_a_phone_signature_for_the_exact_reference() {
        use crate::admin::DeviceClass;
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let phone_key = SigningKey::random(&mut OsRng);
        let desktop_key = SigningKey::random(&mut OsRng);
        let (phone, phone_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &phone_key,
            "Phone",
            DeviceClass::Phone,
        );
        let (desktop, desktop_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &desktop_key,
            "Desktop",
            DeviceClass::Desktop,
        );
        let request = json!({"action":"lookup_session_alert","reference":reference()}).to_string();
        assert_eq!(
            call(
                app.clone(),
                &desktop_cookie,
                signed(&app, &desktop, &desktop_key, &request)
            )
            .await
            .unwrap_err(),
            DENY
        );
        let altered = json!({"action":"lookup_session_alert","reference":"invalid"}).to_string();
        let mut tampered = signed(&app, &phone, &phone_key, &request);
        tampered.request = altered.clone().into();
        assert_eq!(
            call(app.clone(), &phone_cookie, tampered)
                .await
                .unwrap_err(),
            DENY
        );
        assert_eq!(
            call(
                app.clone(),
                &phone_cookie,
                signed(&app, &phone, &phone_key, &altered)
            )
            .await
            .unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(
                app.clone(),
                &phone_cookie,
                signed(&app, &phone, &phone_key, &request)
            )
            .await
            .unwrap()
            .0,
            json!({"status": "unavailable"})
        );
    }

    #[tokio::test]
    async fn live_activity_checks_the_signed_scope_and_reads_without_subscribing() {
        use crate::admin::DeviceClass;
        use ox_desk_core::{
            host_protocol::{LIVE_ACTIVITY_STATUS, LiveActivityStatus, Scope},
            runtime::{Billing, Route, Runtime},
        };

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let app = app(dir.path(), socket);
        let phone_key = SigningKey::random(&mut OsRng);
        let desktop_key = SigningKey::random(&mut OsRng);
        let (phone, phone_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &phone_key,
            "Phone",
            DeviceClass::Phone,
        );
        let (desktop, desktop_cookie) = pair(
            &mut app.state.lock().unwrap(),
            &desktop_key,
            "Desktop",
            DeviceClass::Desktop,
        );
        let scope = Scope {
            project: dir.path().to_owned(),
            route: Route {
                runtime: Runtime::Codex,
                billing: Billing::Subscription,
            },
        };
        let request = json!({"action":"read_live_activity","scope":scope,"thread":"exact-thread"})
            .to_string();
        let mut tampered = signed(&app, &phone, &phone_key, &request);
        tampered.request = request.replace("exact-thread", "other-thread").into();
        assert_eq!(
            call(app.clone(), &phone_cookie, tampered)
                .await
                .unwrap_err(),
            DENY
        );
        assert_eq!(
            call(
                app.clone(),
                &desktop_cookie,
                signed(&app, &desktop, &desktop_key, &request)
            )
            .await
            .unwrap_err(),
            DENY,
        );
        let host_scope = scope.clone();
        let host = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            let hello = crate::bridge::line(&mut reader, &mut buf).await.unwrap();
            assert!(matches!(
                serde_json::from_slice::<Client>(&hello).unwrap(),
                Client::Hello { .. }
            ));
            crate::bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec![LIVE_ACTIVITY_STATUS.into()],
                    routes: vec![host_scope.route.clone()],
                    projects: vec![host_scope.project.clone()],
                    host: None,
                },
            )
            .await
            .unwrap();
            let read = crate::bridge::line(&mut reader, &mut buf).await.unwrap();
            assert!(matches!(serde_json::from_slice::<Client>(&read).unwrap(),
                Client::ReadLiveActivity { scope, thread } if scope == host_scope && thread == "exact-thread"));
            crate::bridge::write(
                &mut writer,
                &Server::LiveActivity {
                    status: LiveActivityStatus::Running {
                        turn: "current-turn".into(),
                    },
                },
            )
            .await
            .unwrap();
        });
        let result = call(
            app.clone(),
            &phone_cookie,
            signed(&app, &phone, &phone_key, &request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(result, json!({"phase":"running","turn":"current-turn"}));
        host.await.unwrap();
    }

    /// A host that answers the lookup handshake, then waits so the test can
    /// revoke the device while the request is in flight.
    async fn serve(
        socket: PathBuf,
        connected: tokio::sync::oneshot::Sender<()>,
        release: tokio::sync::oneshot::Receiver<()>,
    ) {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            assert!(matches!(
                serde_json::from_slice::<Client>(
                    &crate::bridge::line(&mut reader, &mut buf).await.unwrap()
                )
                .unwrap(),
                Client::Hello { .. }
            ));
            crate::bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec![],
                    routes: vec![],
                    projects: vec![],
                    host: None,
                },
            )
            .await
            .unwrap();
            let _ = connected.send(());
            let _ = release.await;
            buf.clear();
            assert!(matches!(
                serde_json::from_slice::<Client>(
                    &crate::bridge::line(&mut reader, &mut buf).await.unwrap()
                )
                .unwrap(),
                Client::Subscribe { scope: None, .. }
            ));
            crate::bridge::write(
                &mut writer,
                &Server::Snapshot {
                    cursor: Cursor {
                        epoch: "fixture".into(),
                        seq: 1,
                    },
                    scopes: vec![],
                },
            )
            .await
            .unwrap();
        });
    }

    /// A session host that stores projects: it answers one hello and one edit,
    /// and hands the test the edit it received.
    async fn serve_projects(socket: PathBuf) -> tokio::task::JoinHandle<Client> {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            let hello: Client =
                serde_json::from_slice(&crate::bridge::line(&mut reader, &mut buf).await.unwrap())
                    .unwrap();
            assert!(matches!(hello, Client::Hello { .. }));
            crate::bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec!["projects".into()],
                    routes: vec![],
                    projects: vec![],
                    host: None,
                },
            )
            .await
            .unwrap();
            let edit: Client =
                serde_json::from_slice(&crate::bridge::line(&mut reader, &mut buf).await.unwrap())
                    .unwrap();
            let Client::EditProject {
                id, edit: change, ..
            } = &edit
            else {
                panic!("an edit");
            };
            // A host that stores a new-thread route reports the one just saved.
            let new_thread_route = match change {
                ox_desk_core::host_protocol::ProjectEdit::NewThreadRoute { route } => route.clone(),
                _ => None,
            };
            crate::bridge::write(
                &mut writer,
                &Server::Projects {
                    id: id.clone(),
                    project: Some("p1".into()),
                    projects: vec![],
                    notes: vec!["kept".into()],
                    revision: Some(4),
                    new_thread_route,
                },
            )
            .await
            .unwrap();
            edit
        })
    }

    #[tokio::test]
    async fn a_signed_worker_rule_edit_reaches_the_host_once() {
        use ox_desk_core::host_protocol::{ProjectEdit, ProjectWorkers};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let host = serve_projects(socket).await;
        let edit = ProjectEdit::Update {
            project: "p1".into(),
            name: None,
            repository: None,
            folders: None,
            workers: Some(ProjectWorkers {
                yolo_grant: Some(true),
                ..Default::default()
            }),
            new_session: None,
        };
        let request = json!({"action":"edit_project","edit":edit,"revision":3}).to_string();
        let envelope = signed(&app, &id, &key, &request);
        let replay = Envelope {
            proof: Proof {
                nonce: envelope.proof.nonce.clone(),
                signature: envelope.proof.signature.clone(),
            },
            request: request.clone().into(),
        };
        // A signature for other text does not carry this edit.
        let mut tampered = signed(&app, &id, &key, &request);
        tampered.request = request.replace("true", "false").into();
        assert_eq!(
            call(app.clone(), &cookie, tampered).await.unwrap_err(),
            DENY
        );
        let reply = call(app.clone(), &cookie, envelope).await.unwrap().0;
        assert_eq!(
            reply,
            json!({"project":"p1","projects":[],"notes":["kept"],"revision":4})
        );
        let Client::EditProject {
            edit: received,
            revision,
            ..
        } = host.await.unwrap()
        else {
            panic!("an edit");
        };
        assert_eq!(received, edit, "the host gets the edit exactly as signed");
        assert_eq!(revision, Some(3));
        // The challenge was used up: the same signed request is refused.
        assert_eq!(call(app.clone(), &cookie, replay).await.unwrap_err(), DENY);
        // The client helper reads the same answer.
        let reply: crate::client::ProjectEditReply = serde_json::from_value(reply).unwrap();
        assert_eq!(reply.revision, Some(4));
    }

    #[tokio::test]
    async fn a_signed_new_thread_route_reaches_the_host_and_comes_back() {
        use ox_desk_core::{host_protocol::ProjectEdit, runtime::Runtime};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let host = serve_projects(socket).await;
        let route = Runtime::Claude.route(Some("fixture/demo".into()));
        let edit = ProjectEdit::NewThreadRoute {
            route: Some(route.clone()),
        };
        let request = json!({"action":"edit_project","edit":edit,"revision":3}).to_string();
        let reply = call(app.clone(), &cookie, signed(&app, &id, &key, &request))
            .await
            .unwrap()
            .0;
        assert_eq!(
            reply["new_thread_route"],
            json!({"runtime":"claude","billing":{"api":"fixture/demo"}})
        );
        let Client::EditProject {
            edit: received,
            revision,
            ..
        } = host.await.unwrap()
        else {
            panic!("an edit");
        };
        assert_eq!((received, revision), (edit, Some(3)));
        let reply: crate::client::ProjectEditReply = serde_json::from_value(reply).unwrap();
        assert_eq!(reply.new_thread_route, Some(route));
    }

    /// A host that answers one hello listing `route`, for the phone's route check.
    async fn serve_hello(socket: PathBuf, route: ox_desk_core::runtime::Route) {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            crate::bridge::line(&mut reader, &mut buf).await.unwrap();
            crate::bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec![],
                    routes: vec![route],
                    projects: vec![],
                    host: None,
                },
            )
            .await
            .unwrap();
        });
    }

    /// "New thread" makes a scratch folder after the phone's sockets said hello.
    /// Opening it goes through the signed `choose_project`, which makes the scope
    /// reachable on every bridge connection, including one whose hello predates it.
    #[tokio::test]
    async fn a_folder_made_after_the_hello_opens_on_an_existing_connection() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let route = ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION;
        let existing = crate::bridge::Access::for_phone(
            Default::default(),
            [route.clone()].into_iter().collect(),
        );
        let scratch = dir.path().join("scratch").join("2026-11-30-0a1b2c3d");
        std::fs::create_dir_all(&scratch).unwrap();
        let scope = ox_desk_core::host_protocol::Scope {
            project: scratch.canonicalize().unwrap(),
            route: route.clone(),
        };
        assert!(!existing.reachable(&app, &scope));
        serve_hello(socket, route.clone()).await;
        let request = json!({"action":"choose_project","path":scratch,"route":route}).to_string();
        let reply = call(app.clone(), &cookie, signed(&app, &id, &key, &request))
            .await
            .unwrap()
            .0;
        assert_eq!(reply["project"], json!(scope.project));
        assert!(existing.reachable(&app, &scope));
    }

    #[tokio::test]
    async fn the_device_is_checked_again_after_the_async_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let (connected, accepted) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        serve(socket, connected, released).await;
        let request = json!({"action":"lookup_approval","reference":reference()}).to_string();
        let envelope = signed(&app, &id, &key, &request);
        let task_app = app.clone();
        let task = tokio::spawn(async move { call(task_app, &cookie, envelope).await });
        accepted.await.unwrap();
        app.state.lock().unwrap().revoke(&id).unwrap();
        release.send(()).unwrap();
        assert_eq!(task.await.unwrap().unwrap_err(), DENY);
    }

    #[tokio::test]
    async fn remote_terminal_grant_and_window_approval_enforce_terminal_capability() {
        use crate::admin::DeviceClass;

        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        let admin_key = SigningKey::random(&mut OsRng);
        let plain_key = SigningKey::random(&mut OsRng);
        let target_key = SigningKey::random(&mut OsRng);
        let ((admin_id, admin_cookie), (plain_id, plain_cookie), (target_id, _)) = {
            let mut state = app.state.lock().unwrap();
            let admin = pair(&mut state, &admin_key, "Admin Phone", DeviceClass::Phone);
            state.terminal_grant(&admin.0, true).unwrap();
            let plain = pair(&mut state, &plain_key, "Plain Phone", DeviceClass::Phone);
            let target = pair(
                &mut state,
                &target_key,
                "Target Desktop",
                DeviceClass::Desktop,
            );
            (admin, plain, target)
        };

        // A non-terminal device CANNOT grant terminal access (403).
        let grant_req =
            json!({"action": "terminal_grant", "device_id": target_id, "allow": true}).to_string();
        assert_eq!(
            call(
                app.clone(),
                &plain_cookie,
                signed(&app, &plain_id, &plain_key, &grant_req)
            )
            .await
            .unwrap_err(),
            DENY
        );
        assert!(
            app.state
                .lock()
                .unwrap()
                .terminal_generation(&target_id)
                .is_none()
        );

        // A terminal-granted operator device CAN grant and revoke terminal access.
        let reply = call(
            app.clone(),
            &admin_cookie,
            signed(&app, &admin_id, &admin_key, &grant_req),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["status"], "applied");
        assert!(
            app.state
                .lock()
                .unwrap()
                .terminal_generation(&target_id)
                .is_some()
        );
        let revoke_req =
            json!({"action": "terminal_grant", "device_id": target_id, "allow": false}).to_string();
        let reply = call(
            app.clone(),
            &admin_cookie,
            signed(&app, &admin_id, &admin_key, &revoke_req),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["status"], "applied");
        assert!(
            app.state
                .lock()
                .unwrap()
                .terminal_generation(&target_id)
                .is_none()
        );

        // Window approval with `terminal: true`: refused for non-terminal device, allowed for terminal-granted device.
        let pending_id = {
            let mut state = app.state.lock().unwrap();
            state.open_window().unwrap();
            let k = SigningKey::random(&mut OsRng);
            let pub_k = B64.encode(k.verifying_key().to_encoded_point(false).as_bytes());
            state
                .request_window(&pub_k, "Joining Desktop", DeviceClass::Desktop)
                .unwrap()
                .id
        };
        let approve_terminal =
            json!({"action": "approve_pending", "id": pending_id, "terminal": true}).to_string();
        assert_eq!(
            call(
                app.clone(),
                &plain_cookie,
                signed(&app, &plain_id, &plain_key, &approve_terminal)
            )
            .await
            .unwrap_err(),
            DENY
        );
        let reply = call(
            app.clone(),
            &admin_cookie,
            signed(&app, &admin_id, &admin_key, &approve_terminal),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["status"], "approved");
        let devices = app.state.lock().unwrap().reply(None).devices;
        let joined = devices
            .iter()
            .find(|d| d.label == "Joining Desktop")
            .expect("approved device registered");
        assert!(
            joined.terminal,
            "approved device should hold terminal access"
        );

        // `confirm_terminal_start` defaults to false and toggles cleanly via `/api/settings`.
        let read_confirm = r#"{"action":"confirm_terminal_start"}"#;
        let reply = call(
            app.clone(),
            &plain_cookie,
            signed(&app, &plain_id, &plain_key, read_confirm),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["confirm_terminal_start"], false);
        let set_confirm = r#"{"action":"confirm_terminal_start","enabled":true}"#;
        let reply = call(
            app.clone(),
            &plain_cookie,
            signed(&app, &plain_id, &plain_key, set_confirm),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["confirm_terminal_start"], true);
        let devices_reply = call(
            app.clone(),
            &plain_cookie,
            signed(&app, &plain_id, &plain_key, r#"{"action":"devices"}"#),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(devices_reply["confirm_terminal_start"], true);
        assert_eq!(devices_reply["pairing_expiry_days"], 30);

        // `pairing_expiry` defaults to 30 days and can be disabled (`null` / `"never"`) or set.
        let read_expiry = call(
            app.clone(),
            &plain_cookie,
            signed(
                &app,
                &plain_id,
                &plain_key,
                r#"{"action":"pairing_expiry"}"#,
            ),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(read_expiry["days"], 30);
        let set_never = call(
            app.clone(),
            &plain_cookie,
            signed(
                &app,
                &plain_id,
                &plain_key,
                r#"{"action":"pairing_expiry","days":"never"}"#,
            ),
        )
        .await
        .unwrap()
        .0;
        assert!(set_never["days"].is_null());
        let set_90 = call(
            app.clone(),
            &plain_cookie,
            signed(
                &app,
                &plain_id,
                &plain_key,
                r#"{"action":"pairing_expiry","days":90}"#,
            ),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(set_90["days"], 90);
        let set_null = call(
            app.clone(),
            &plain_cookie,
            signed(
                &app,
                &plain_id,
                &plain_key,
                r#"{"action":"pairing_expiry","days":null}"#,
            ),
        )
        .await
        .unwrap()
        .0;
        assert!(set_null["days"].is_null());
    }

    #[tokio::test]
    async fn project_picker_allows_phone_api_routes_dotfiles_and_folder_creation() {
        use crate::admin::DeviceClass;
        use ox_desk_core::{host_protocol::Scope, runtime::Runtime};

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".hidden")).unwrap();
        std::fs::create_dir_all(workspace.join("visible")).unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (phone_id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", DeviceClass::Phone)
        };

        // Default `browse_folders` hides dotfiles; `show_hidden: true` includes them.
        let hidden_off =
            json!({"action": "browse_folders", "path": workspace, "after": null}).to_string();
        let reply = call(
            app.clone(),
            &cookie,
            signed(&app, &phone_id, &key, &hidden_off),
        )
        .await
        .unwrap()
        .0;
        let names: Vec<_> = reply["folders"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(names, vec!["visible"]);

        let hidden_on = json!({
            "action": "browse_folders",
            "path": workspace,
            "after": null,
            "show_hidden": true
        })
        .to_string();
        let reply = call(
            app.clone(),
            &cookie,
            signed(&app, &phone_id, &key, &hidden_on),
        )
        .await
        .unwrap()
        .0;
        let names: Vec<_> = reply["folders"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(names, vec![".hidden", "visible"]);

        // `create_folder` creates a subfolder and refuses traversal names.
        let create = json!({
            "action": "create_folder",
            "parent": workspace,
            "name": "fresh-project"
        })
        .to_string();
        let reply = call(app.clone(), &cookie, signed(&app, &phone_id, &key, &create))
            .await
            .unwrap()
            .0;
        assert!(workspace.join("fresh-project").is_dir());
        assert_eq!(
            reply["path"],
            json!(workspace.join("fresh-project").canonicalize().unwrap())
        );
        // Each refusal is a sentence the phone and desktop show, and creates nothing.
        let refused = |parent: &std::path::Path, name: &str| {
            let request =
                json!({"action": "create_folder", "parent": parent, "name": name}).to_string();
            let app = app.clone();
            let signed = signed(&app, &phone_id, &key, &request);
            let cookie = cookie.clone();
            async move {
                let reply = call(app, &cookie, signed).await.unwrap().0;
                assert!(reply.get("path").is_none(), "{reply}");
                reply["error"].as_str().unwrap().to_owned()
            }
        };
        assert_eq!(
            refused(&workspace, "../escape").await,
            "A folder name cannot contain / or \\."
        );
        assert_eq!(
            refused(&workspace, "..").await,
            "A folder cannot be named . or .."
        );
        assert_eq!(refused(&workspace, "  ").await, "Enter a folder name.");
        assert!(!dir.path().join("escape").exists());
        assert!(
            refused(&workspace, "fresh-project")
                .await
                .starts_with("fresh-project already exists in ")
        );
        // Only the last component is made: a missing parent is not created.
        let missing = workspace.join("missing");
        assert!(
            refused(&missing, "child")
                .await
                .ends_with("is not a folder on this host.")
        );
        assert!(!missing.exists());

        // Phone `choose_project` allows any API route (`route.is_api()`) even if not listed in Hello routes,
        // and `discovered` evicts oldest entries at capacity instead of returning 429.
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut reader = tokio::io::BufReader::new(&mut stream);
                    let mut line = Vec::new();
                    if crate::bridge::line(&mut reader, &mut line).await.is_ok() {
                        let hello = Server::Hello {
                            version: VERSION,
                            projects: vec![],
                            routes: vec![],
                            capabilities: vec![],
                            host: None,
                        };
                        let _ = crate::bridge::write(&mut stream, &hello).await;
                    }
                });
            }
        });
        let first_scope = Scope {
            project: PathBuf::from("/evict-0"),
            route: Runtime::Codex.route(Some("demo/model".into())),
        };
        {
            let mut known = app.discovered.lock().unwrap();
            known.insert(first_scope.clone());
            for i in 1..super::super::DiscoveredScopes::CAPACITY {
                known.insert(Scope {
                    project: PathBuf::from(format!("/evict-{i}")),
                    route: Runtime::Codex.route(Some("demo/model".into())),
                });
            }
            assert_eq!(known.len(), super::super::DiscoveredScopes::CAPACITY);
        }
        let api_route = Runtime::OpenCode.route(Some("openrouter/model".into()));
        let choose = json!({
            "action": "choose_project",
            "path": workspace.join("fresh-project"),
            "route": api_route,
        })
        .to_string();
        let reply = call(app.clone(), &cookie, signed(&app, &phone_id, &key, &choose))
            .await
            .unwrap()
            .0;
        assert_eq!(
            reply["project"],
            json!(workspace.join("fresh-project").canonicalize().unwrap())
        );
        let known = app.discovered.lock().unwrap();
        assert_eq!(known.len(), super::super::DiscoveredScopes::CAPACITY);
        assert!(
            !known.contains(&first_scope),
            "oldest discovered scope should have been evicted"
        );
        server_task.abort();
    }

    #[tokio::test]
    async fn choose_project_allows_deleted_worktree_when_host_hello_still_lists_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let app = app(dir.path(), socket.clone());
        let key = SigningKey::random(&mut OsRng);
        let (phone_id, cookie) = {
            let mut state = app.state.lock().unwrap();
            pair(&mut state, &key, "Phone", crate::admin::DeviceClass::Phone)
        };
        let src = dir.path().join("src");
        let worktree = src.join("oxe-wt-v0510");
        std::fs::create_dir_all(&worktree).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&src, &alias).unwrap();
        let canonical_worktree = worktree.canonicalize().unwrap();
        let symlink_worktree = alias.join("oxe-wt-v0510");
        std::fs::remove_dir_all(&worktree).unwrap();

        let route = ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION;
        let known_project = canonical_worktree.clone();
        let hello_route = route.clone();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let project = known_project.clone();
                let route = hello_route.clone();
                tokio::spawn(async move {
                    let mut reader = tokio::io::BufReader::new(&mut stream);
                    let mut buf = Vec::new();
                    if crate::bridge::line(&mut reader, &mut buf).await.is_ok() {
                        let _ = crate::bridge::write(
                            &mut stream,
                            &ox_desk_core::host_protocol::Server::Hello {
                                version: ox_desk_core::host_protocol::VERSION,
                                capabilities: vec![],
                                routes: vec![route],
                                projects: vec![project],
                                host: None,
                            },
                        )
                        .await;
                    }
                });
            }
        });

        let request =
            json!({"action":"choose_project","path":symlink_worktree,"route":route}).to_string();
        let reply = call(
            app.clone(),
            &cookie,
            signed(&app, &phone_id, &key, &request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(reply["project"], json!(canonical_worktree));
        assert!(
            app.discovered
                .lock()
                .unwrap()
                .contains(&ox_desk_core::host_protocol::Scope {
                    project: canonical_worktree,
                    route: route.clone(),
                })
        );

        // Unknown deleted directories are still rejected with 400 Bad Request.
        let unknown = dir.path().join("src").join("never-existed");
        let bad_request =
            json!({"action":"choose_project","path":unknown,"route":route}).to_string();
        let err = call(
            app.clone(),
            &cookie,
            signed(&app, &phone_id, &key, &bad_request),
        )
        .await
        .unwrap_err();
        assert_eq!(err, StatusCode::BAD_REQUEST);

        server_task.abort();
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use crate::host_updates::{self, Channel, Command, Mode};

    #[test]
    fn the_phone_update_envelope_is_the_signed_device_action_the_host_handles() {
        // The phone sends `host_updates::request(...)` as the settings body.
        let action: DeviceAction =
            serde_json::from_value(host_updates::request(Command::SetMode {
                mode: Mode::Automatic,
            }))
            .unwrap();
        assert!(matches!(
            action,
            DeviceAction::HostUpdate {
                command: Command::SetMode {
                    mode: Mode::Automatic
                }
            }
        ));
        let action: DeviceAction =
            serde_json::from_value(host_updates::request(Command::SetChannel {
                channel: Channel::Dev,
            }))
            .unwrap();
        assert!(matches!(
            action,
            DeviceAction::HostUpdate {
                command: Command::SetChannel {
                    channel: Channel::Dev
                }
            }
        ));
    }
}
