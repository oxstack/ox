//! Narrow operations a receiving host may offer to a linked host.
use ox_host_service::managed_install;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Estimate,
    CheckProject { id: uuid::Uuid },
    Reclaim { id: uuid::Uuid },
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Usage {
    packages: usize,
    estimated_bytes: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Receipt {
    Pending,
    Complete { removed: Usage },
}

pub(crate) fn package_store() -> Option<PathBuf> {
    managed_install::package_store(&std::env::current_exe().ok()?)
}

fn cached_bytes(root: &Path) -> io::Result<u64> {
    let device = fs::symlink_metadata(root)?.dev();
    let mut stack = vec![root.to_owned()];
    let mut bytes = 0u64;
    while let Some(path) = stack.pop() {
        let meta = fs::symlink_metadata(&path)?;
        if meta.dev() != device {
            return Err(io::Error::other("A package contains a mounted directory."));
        }
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                stack.push(entry?.path());
            }
        } else if meta.nlink() == 1 {
            bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
        }
    }
    Ok(bytes)
}

fn protected(store: &Path) -> io::Result<Vec<PathBuf>> {
    let current = store.join("current").canonicalize()?;
    let previous = match fs::symlink_metadata(store.join("previous")) {
        Ok(_) => Some(store.join("previous").canonicalize()?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let pending = match File::open(store.join("pending.json")) {
        Ok(file) => {
            #[derive(Deserialize)]
            struct Candidate {
                digest: String,
            }
            let (_, pending): (Value, Candidate) = serde_json::from_reader(file)?;
            if pending.digest.len() != 64
                || !pending.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(io::Error::other("The staged update record is invalid."));
            }
            Some(store.join(format!("release-{}", pending.digest)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok(std::iter::once(current)
        .chain(previous)
        .chain(pending)
        .collect())
}

fn sweep(store: &Path, protected: &[PathBuf], reclaim: bool) -> io::Result<Usage> {
    let mut usage = Usage::default();
    let entries = fs::read_dir(store)?.collect::<io::Result<Vec<_>>>()?;
    for entry in entries {
        let path = entry.path();
        if protected.contains(&path) || !managed_install::managed_release(&path) {
            continue;
        }
        let Ok(lease) = managed_install::try_release_lease(&path) else {
            continue;
        };
        let Ok(bytes) = cached_bytes(&path) else {
            continue;
        };
        let result = if reclaim {
            managed_install::retire_release(store, &path)
        } else {
            Ok(())
        };
        let _ = lease.unlock();
        result?;
        usage.packages += 1;
        usage.estimated_bytes = usage.estimated_bytes.saturating_add(bytes);
    }
    Ok(usage)
}

pub(crate) fn execute(state_dir: &Path, source: &str, request: Request) -> io::Result<Value> {
    let store = package_store().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "This installation has no managed OX package cache.",
        )
    })?;
    run(&store, state_dir, source, request)
}

fn run(store: &Path, state_dir: &Path, source: &str, request: Request) -> io::Result<Value> {
    // The store path comes from the active executable, not from the request.
    let lock = managed_install::try_update_lock(store)?;
    let result = run_locked(store, state_dir, source, request);
    let _ = lock.unlock();
    result
}

fn run_locked(store: &Path, state_dir: &Path, source: &str, request: Request) -> io::Result<Value> {
    if matches!(request, Request::CheckProject { .. }) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let protected = protected(store)?;
    let Request::Reclaim { id } = request else {
        return Ok(json!({"status":"estimated", "eligible":sweep(store, &protected, false)?}));
    };
    let source = uuid::Uuid::parse_str(source).map_err(io::Error::other)?;
    let receipts = state_dir.join("cleanup-receipts");
    crate::state::private_dir(&receipts)?;
    let name = format!("{source}-{id}.json");
    match File::open(receipts.join(&name)) {
        Ok(file) => {
            return match serde_json::from_reader(file)? {
                Receipt::Pending => Ok(json!({"status":"outcome_unknown","id":id,
                "eligible_now":sweep(store, &protected, false)?})),
                done @ Receipt::Complete { .. } => Ok(json!(done)),
            };
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    crate::state::write_registry(&receipts, &name, &Receipt::Pending)?;
    let removed = sweep(store, &protected, true)?;
    let done = Receipt::Complete { removed };
    crate::state::write_registry(&receipts, &name, &done)?;
    Ok(json!(done))
}

/// Run through the caller's own host links. The stable destination ID comes
/// from signed inventory and can never match another link by display name.
pub fn call(registry: &Path, destination: &str, request: Request) -> io::Result<Value> {
    let hosts = crate::paired_hosts::worker_links(registry)?;
    let host = hosts
        .iter()
        .find(|host| host.id.eq_ignore_ascii_case(destination))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Choose a linked host ID from list_ox_hosts.",
            )
        })?;
    crate::server::background_keychain().map_err(io::Error::other)?;
    let client = host.client()?;
    crate::client::runtime()?.block_on(client.worker_request(json!({
        "action":"maintenance", "request":request
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn cleanup_preserves_active_staged_and_leased_packages_and_replays_the_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().canonicalize().unwrap().join("packages");
        let state = temp.path().join("state");
        fs::create_dir(&store).unwrap();
        crate::state::private_dir(&state).unwrap();
        let packages: Vec<_> = (0..6)
            .map(|n| {
                let path = store.join(format!("release-{n:064x}"));
                fs::create_dir(&path).unwrap();
                fs::write(path.join(".in-use"), "").unwrap();
                fs::write(path.join("package"), vec![42; 4096]).unwrap();
                path
            })
            .collect();
        symlink(&packages[0], store.join("current")).unwrap();
        symlink(&packages[1], store.join("previous")).unwrap();
        symlink(&packages[3], store.join(format!("release-{:064x}", 99))).unwrap();
        fs::write(
            store.join("pending.json"),
            json!([packages[0], {"digest":format!("{:064x}", 2)}]).to_string(),
        )
        .unwrap();
        let lease = File::open(packages[3].join(".in-use")).unwrap();
        lease.lock_shared().unwrap();
        let update = managed_install::try_update_lock(&store).unwrap();
        let source = "25fe4a46-d1a8-40b4-9ae1-09dd59557a41";
        assert_eq!(
            run(&store, &state, source, Request::Estimate)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        update.unlock().unwrap();
        let estimate = run(&store, &state, source, Request::Estimate).unwrap();
        assert_eq!(estimate["eligible"]["packages"], 2);
        assert!(packages.iter().all(|path| path.exists()));
        let request = Request::Reclaim {
            id: uuid::Uuid::from_u128(1),
        };
        let outcome = run(&store, &state, source, request).unwrap();
        assert_eq!(outcome["status"], "complete");
        assert_eq!(outcome["removed"], estimate["eligible"]);
        assert!(packages[..4].iter().all(|path| path.exists()));
        assert!(packages[4..].iter().all(|path| !path.exists()));
        assert!(
            fs::symlink_metadata(store.join(format!("release-{:064x}", 99)))
                .unwrap()
                .is_symlink()
        );
        lease.unlock().unwrap();
        assert_eq!(run(&store, &state, source, request).unwrap(), outcome);
        assert!(packages[3].exists());
        let id = uuid::Uuid::from_u128(2);
        crate::state::write_registry(
            &state.join("cleanup-receipts"),
            &format!("{source}-{id}.json"),
            &Receipt::Pending,
        )
        .unwrap();
        assert_eq!(
            run(&store, &state, source, Request::Reclaim { id }).unwrap()["status"],
            "outcome_unknown"
        );
        assert!(packages[3].exists());
    }
}
