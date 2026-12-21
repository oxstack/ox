//! Operator control of outbound worker links. These registrations use their
//! own keys and directory. Receiving-host settings govern each inbound link.
use super::{App, DENY, ErrCode};
pub use crate::admin::WorkerLinkAction as Action;
use crate::{
    client::{self, Invitation},
    paired_hosts::{self, SavedHost},
};
use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use std::io;

pub(super) async fn apply(
    app: App,
    device: String,
    action: Action,
) -> Result<Json<Value>, ErrCode> {
    let slot = super::remote_settings::HELPERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let check = app.clone();
    let caller = device.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        execute(&check, Some(&caller), action)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !app.state.lock().unwrap().alive(&device) {
        return Err(DENY);
    }
    Ok(Json(
        result.unwrap_or_else(|e| json!({"error":e.to_string()})),
    ))
}

fn describe(h: &SavedHost) -> Value {
    json!({"id":h.id, "origin":h.origin, "name":h.name})
}

pub(super) fn execute(app: &App, device: Option<&str>, action: Action) -> io::Result<Value> {
    if let Action::EditHostUse { id, before, after } = action {
        let state = app.state.lock().unwrap();
        if device.is_some_and(|caller| !state.alive(caller)) {
            return Err(io::Error::other("This device needs to pair again."));
        }
        let applied = state.edit_host_use(&id, &before, after)?;
        return Ok(json!({"host_use":applied}));
    }
    if let Action::EditHostCleanup {
        id,
        before,
        enabled,
    } = action
    {
        if enabled && crate::maintenance::package_store().is_none() {
            return Err(io::Error::other(
                "This installation has no managed OX package cache.",
            ));
        }
        let state = app.state.lock().unwrap();
        if device.is_some_and(|caller| !state.alive(caller)) {
            return Err(io::Error::other("This device needs to pair again."));
        }
        state.edit_cleanup_access(&id, before, enabled)?;
        return Ok(json!({"cleanup":enabled}));
    }
    if let Action::EditHostPause { id, before, length } = action {
        let paused = client::runtime()?.block_on(set_pause(
            app,
            device.map(str::to_owned),
            id,
            before,
            length,
        ))?;
        return Ok(json!({"status":"applied","pause":paused}));
    }
    if matches!(
        action,
        Action::ProjectCheckChoices | Action::EditProjectCheck { .. }
    ) {
        let host = {
            let state = app.state.lock().unwrap();
            if device.is_some_and(|caller| !state.alive(caller)) {
                return Err(io::Error::other("This device needs to pair again."));
            }
            state.host_id()?
        };
        let runtime = client::runtime()?;
        return match action {
            Action::ProjectCheckChoices => {
                let projects = runtime.block_on(crate::project_check::projects(app, &host))?;
                Ok(json!({"projects":projects}))
            }
            Action::EditProjectCheck {
                id,
                before,
                project,
            } => {
                let selected = if let Some(path) = project {
                    let choices = runtime.block_on(crate::project_check::projects(app, &host))?;
                    Some(
                        choices
                            .into_iter()
                            .find(|choice| choice.project == path)
                            .ok_or_else(|| {
                                io::Error::other(
                                    "The registered project or isolation capability changed.",
                                )
                            })?,
                    )
                } else {
                    None
                };
                let caller = device.map(str::to_owned);
                let enabled = selected.is_some();
                runtime.block_on(super::run_state_disk(
                    app,
                    move |state| {
                        if caller.as_deref().is_some_and(|caller| !state.alive(caller)) {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "This device needs to pair again.",
                            ));
                        }
                        Ok((
                            Some(state.prepare_project_check(&id, before, selected)?),
                            (),
                        ))
                    },
                    |state, _| state.signal(),
                ))?;
                if enabled {
                    app.shells.end_denied(&app.state);
                }
                Ok(json!({"status":"applied"}))
            }
            _ => unreachable!("matched a project check action"),
        };
    }
    let (registry, destinations, source_id, name, origin) = {
        let s = app.state.lock().unwrap();
        if device.is_some_and(|id| !s.alive(id)) {
            return Err(io::Error::other("This device needs to pair again."));
        }
        (
            s.worker_links_path(),
            s.key_destinations_path(),
            s.host_id()?,
            s.host_profile(None)?.name,
            s.reply(None).iroh,
        )
    };
    let rows = paired_hosts::worker_links(&registry)?;
    let acceptable = |expected: Option<&SavedHost>, current: &[SavedHost], new: &SavedHost| {
        let matching = |h: &&SavedHost| h.id == new.id || h.origin == new.origin;
        let old = rows.iter().find(matching);
        let now = current.iter().find(matching);
        let unchanged = match (old, now) {
            (None, None) => true,
            (Some(old), Some(now)) => {
                old.same_pairing(now) && now.id == new.id && now.origin == new.origin
            }
            _ => false,
        };
        device.is_none_or(|id| app.state.lock().unwrap().alive(id))
            && expected.is_none_or(|h| h.id == new.id && h.origin == new.origin)
            && new.id != source_id
            && unchanged
    };
    let label = if name.is_empty() {
        paired_hosts::device_label()
    } else {
        name
    };
    let label: String = label.chars().take(64).collect();
    let pair = |invitation: Invitation, expected: Option<&SavedHost>| -> io::Result<Value> {
        let host = paired_hosts::enroll(
            invitation,
            &label,
            &registry,
            true,
            Some(&source_id),
            |current, new| acceptable(expected, current, new),
        )?;
        Ok(describe(&host))
    };
    match action {
        Action::EditHostUse { .. }
        | Action::EditHostCleanup { .. }
        | Action::EditHostPause { .. }
        | Action::ProjectCheckChoices
        | Action::EditProjectCheck { .. } => {
            unreachable!("handled before loading outbound links")
        }
        Action::WorkerLinks => {
            let known = paired_hosts::destinations(&destinations)?
                .into_iter()
                .filter(|h| {
                    h.id != source_id
                        && !h.is_legacy_tailscale()
                        && Some(&h.origin) != origin.as_ref()
                        && !rows.iter().any(|r| r.id == h.id || r.origin == h.origin)
                })
                .map(|h| describe(&h))
                .collect::<Vec<_>>();
            let state = app.state.lock().unwrap();
            let incoming = state
                .reply(None)
                .worker_hosts
                .into_iter()
                .collect::<Vec<_>>();
            let host_use = state.host_uses(&incoming)?;
            let cleanup = if crate::maintenance::package_store().is_some() {
                Some(
                    incoming
                        .iter()
                        .filter_map(|device| {
                            let source = &device.worker.as_ref()?.source;
                            Some(
                                state
                                    .cleanup_access(source)
                                    .map(|allowed| (device.id.clone(), allowed)),
                            )
                        })
                        .collect::<io::Result<std::collections::HashMap<_, _>>>()?,
                )
            } else {
                None
            };
            let paused: std::collections::HashMap<_, _> = incoming
                .iter()
                .filter_map(|device| {
                    state
                        .host_pause(&device.id)
                        .map(|pause| (device.id.clone(), pause))
                })
                .collect();
            let project_checks = state.project_checks()?;
            let mode_policy = state.mode_policy(None).ok();
            Ok(
                json!({"hosts":rows.iter().map(describe).collect::<Vec<_>>(), "available":known, "incoming":incoming,
                    "supports_session_moves": app.moves.is_some(),
                    "supports_routine_access": app.jobs.is_some(), "mode_policy": mode_policy, "host_use": host_use, "cleanup": cleanup, "paused": paused, "project_checks":project_checks}),
            )
        }
        Action::LinkPairedHost { host } => {
            super::background_keychain().map_err(io::Error::other)?;
            let target = paired_hosts::destinations(&destinations)?
                .into_iter()
                .find(|h| h.id == host && Some(&h.origin) != origin.as_ref() && h.id != source_id)
                .ok_or_else(|| io::Error::other("This host is no longer paired."))?;
            let invite = target
                .settings(json!({"action":"invite_worker_host"}))
                .map_err(|e| {
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                    ) {
                        io::Error::other("Update the receiving host to create a worker invitation.")
                    } else {
                        e
                    }
                })?;
            let link = invite["share"]["url"]
                .as_str()
                .or_else(|| invite["url"].as_str())
                .ok_or_else(|| {
                    io::Error::other("Update the receiving host to create a worker invitation.")
                })?;
            let invitation = Invitation::parse(link, "")?;
            if invitation.origin != target.origin {
                return Err(io::Error::other("The receiver's pairing address changed."));
            }
            pair(invitation, Some(&target))
        }
        Action::AddWorkerLink { address, code } => {
            super::background_keychain().map_err(io::Error::other)?;
            if paired_hosts::window_address(&address, &code) {
                // An address with no code and no invitation fragment means the
                // host is waiting in a pairing window, so nothing is redeemed.
                let target = paired_hosts::window_origin(&address).map_err(|_| {
                    io::Error::other("Enter the host's address, or paste its invitation link.")
                })?;
                let host = paired_hosts::enroll_window(
                    &target,
                    &label,
                    &registry,
                    true,
                    Some(&source_id),
                    |current, new| acceptable(None, current, new),
                )?;
                Ok(describe(&host))
            } else {
                pair(Invitation::parse(&address, &code)?, None)
            }
        }
        Action::AddWorkerLinkWindow { origin: target } => {
            super::background_keychain().map_err(io::Error::other)?;
            let target = crate::pairing::host_origin(target.trim().trim_end_matches('/'))
                .ok_or_else(|| io::Error::other("That is not an OX host address."))?;
            let host = paired_hosts::enroll_window(
                &target,
                &label,
                &registry,
                true,
                Some(&source_id),
                |current, new| acceptable(None, current, new),
            )
            .map_err(|e| {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    io::Error::other(
                        "That host is not waiting for a device. Open a pairing window there and try again.",
                    )
                } else {
                    e
                }
            })?;
            Ok(describe(&host))
        }
        Action::RemoveWorkerLink { host } => {
            super::background_keychain().map_err(io::Error::other)?;
            let target = rows
                .iter()
                .find(|h| h.id == host)
                .ok_or_else(|| io::Error::other("Unknown worker host."))?;
            let revoked = target
                .client()
                .and_then(|c| {
                    client::runtime()?.block_on(c.worker_request(json!({"action":"revoke_self"})))
                })
                .is_ok();
            target.forget_from(&registry)?;
            Ok(json!({"removed":true, "revoked":revoked}))
        }
    }
}

async fn set_pause(
    app: &App,
    caller: Option<String>,
    id: String,
    before: Option<crate::devices::HostPause>,
    length: Option<crate::devices::PauseLength>,
) -> io::Result<Option<crate::devices::HostPause>> {
    super::run_state_disk(
        app,
        move |state| {
            if caller.as_deref().is_some_and(|caller| !state.alive(caller)) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "This device needs to pair again.",
                ));
            }
            let (staged, pause) = state.prepare_worker_pause(&id, before, length)?;
            Ok((Some(staged), pause))
        },
        |state, _| state.signal(),
    )
    .await
}

pub(super) fn start_pause_timer(app: App) {
    let mut changes = app.state.lock().unwrap().changed.subscribe();
    tokio::spawn(async move {
        loop {
            let next = app.state.lock().unwrap().next_pause_expiry();
            match next {
                Some((id, pause, wait)) if wait.is_zero() => {
                    match set_pause(&app, None, id, Some(pause), None).await {
                        Ok(_) => (),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                        Err(_) => tokio::time::sleep(std::time::Duration::from_secs(5)).await,
                    }
                }
                Some((_, _, wait)) => {
                    tokio::select! {
                        _ = tokio::time::sleep(wait.min(std::time::Duration::from_secs(60))) => (),
                        change = changes.changed() => if change.is_err() { break; },
                    }
                }
                None => {
                    if changes.changed().await.is_err() {
                        break;
                    }
                }
            }
        }
    });
}
