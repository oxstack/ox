//! Remote access by the host's key and its same-user desktop administration interface.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod access;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod admin;
#[cfg(any(feature = "client", feature = "server"))]
pub mod approval_ref;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod bridge;
#[cfg(feature = "client")]
pub mod client;
pub mod devices;
pub mod host_profile;
pub mod host_service;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod host_shell;
pub mod host_updates;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod inventory;
#[cfg(feature = "client")]
pub mod iroh_link;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod live_activity;
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod paired_hosts;
mod pairing;
pub use pairing::{
    Grants, LEGACY_TAILSCALE_HELP, Role, is_legacy_tailscale, session_url, short_address,
};
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod maintenance;
#[cfg(feature = "client")]
pub mod phone_link;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod project_check;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod push;
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod push_relay;
pub mod push_service;
pub mod relay;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod server;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod state;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod worker_checkout;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub use server::{run, run_with_jobs, run_with_receivers};
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod linked_jobs;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod memory_sync;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod move_manifest;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod move_transport;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod worker_result;

/// Check whether an active paired operator device currently holds a `terminal` grant on `host_dir`.
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub fn device_has_terminal(host_dir: &std::path::Path, device_id: &str) -> std::io::Result<bool> {
    let state = state::State::inspect(host_dir)?;
    Ok(state.terminal_generation(device_id).is_some())
}

/// Check whether an active incoming host link `(device_id, source)` currently holds
/// both `may_manage_routines` and `may_run_commands` on `host_dir`.
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub fn link_may_run_routine_gates(
    host_dir: &std::path::Path,
    device_id: &str,
    source: &str,
) -> std::io::Result<bool> {
    let state = state::State::inspect(host_dir)?;
    Ok(state
        .worker_grant(device_id)
        .is_some_and(|g| g.source == source && g.may_manage_routines && g.may_run_commands))
}

/// Check whether an active incoming host link `(device_id, source)` currently holds
/// `may_manage_routines`, `may_run_commands`, and a `Level::Yolo` permission ceiling
/// for agent-authored routine gate commands.
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub fn link_may_run_agent_routine_gates(
    host_dir: &std::path::Path,
    device_id: &str,
    source: &str,
) -> std::io::Result<bool> {
    let state = state::State::inspect(host_dir)?;
    Ok(state.worker_grant(device_id).is_some_and(|g| {
        g.source == source
            && g.may_manage_routines
            && g.may_run_commands
            && g.ceiling >= ox_desk_core::modes::Level::Yolo
    }))
}

/// Check whether the incoming host link associated with move `transfer` from `source`
/// holds `may_sync_memory` on `host_dir`.
///
/// Returns `Ok(None)` only when `host_dir` has no `remote.json` / `incoming-worker-hosts.json`
/// registries (e.g. isolated engine-only unit tests without an `ox-host-web` pairing state).
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub fn move_link_may_sync_memory(
    host_dir: &std::path::Path,
    transfer: &str,
    source: &str,
) -> std::io::Result<Option<bool>> {
    if !host_dir.join("remote.json").is_file()
        && !host_dir.join("incoming-worker-hosts.json").is_file()
    {
        return Ok(None);
    }
    let state = state::State::inspect(host_dir)?;
    if let Some(allowed) = state.move_transfer_may_sync_memory(transfer, source)? {
        return Ok(Some(allowed));
    }
    Ok(Some(state.any_worker_grant_may_sync_memory(source)))
}

/// Check whether local incoming link policy on `host_dir` permits outgoing memory transfer
/// to `peer_host_id`. When no incoming grant exists for `peer_host_id` (a one-way outgoing
/// link), returns `Ok(true)` so the destination host's live grant decides; when an incoming
/// grant for `peer_host_id` exists locally, requires `may_sync_memory` to remain enabled.
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub fn local_peer_memory_policy_allows(
    host_dir: &std::path::Path,
    peer_host_id: &str,
) -> std::io::Result<bool> {
    if !host_dir.join("remote.json").is_file()
        && !host_dir.join("incoming-worker-hosts.json").is_file()
    {
        return Ok(true);
    }
    let state = state::State::inspect(host_dir)?;
    if !state.has_worker_grant_for_source(peer_host_id) {
        return Ok(true);
    }
    Ok(state.any_worker_grant_may_sync_memory(peer_host_id))
}

#[cfg(all(
    test,
    feature = "server",
    not(any(target_os = "ios", target_os = "android"))
))]
mod fixture {
    #[test]
    #[ignore = "launched by the disposable browser fixture"]
    fn browser_service() {
        let dir =
            std::env::var_os("OX_TEST_REMOTE_DIR").expect("isolated browser test state directory");
        let root = std::path::PathBuf::from(dir);
        let store = root.join("managed-host-fixture");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("headless"), []).unwrap();
        let updates = super::host_updates::Controller::open(&root, Some(&store), "1.0.0").unwrap();
        assert!(super::host_updates::UPDATES.set(updates).is_ok());
        super::run(root.clone(), root.join("mock-host.sock")).unwrap();
    }
}

#[cfg(any(feature = "client", feature = "server"))]
pub mod terminal_protocol;

#[cfg(feature = "client")]
pub mod terminal_command;

#[cfg(feature = "client")]
mod stream_compression;
