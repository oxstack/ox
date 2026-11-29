//! Remote access service and its same-user desktop administration interface.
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
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod discovery;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod host_profile;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod host_updates;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod inventory;
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod paired_hosts;
mod pairing;
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod phone_link;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod push;
#[cfg(all(feature = "client", not(any(target_os = "ios", target_os = "android"))))]
pub mod push_relay;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod serve;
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

#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
mod cartridges;

#[cfg(any(feature = "client", feature = "server"))]
pub mod terminal_protocol;
