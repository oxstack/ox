//! File boundary shared by the move sender and authenticated staging receiver.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PLAN: &str = "plan.json";
pub const TRANSCRIPT: &str = "transcript.archive";
pub const CHECKOUT: &str = "checkout.bundle";
pub const PORTABLE_TASK: &str = "portable-task-v1.json";
pub const PORTABLE_MOVE_CAPABILITY: &str = "portable_task_v1";
pub const PORTABLE_MOVE_MEMORY_CAPABILITY: &str = "portable_task_memory_v1";
pub const MEMORY_SHARING_DISABLED_ERROR: &str =
    "Memory sharing (may_sync_memory) is disabled for this host link.";

pub fn is_memory_sharing_disabled_error(err: &std::io::Error) -> bool {
    err.to_string().contains("may_sync_memory")
}

/// Default maximum serialized byte size for `portable-task-v1.json` (8 MiB).
/// Override with `OX_MAX_PORTABLE_SIDECAR_BYTES` (`0` = unlimited).
pub const MAX_PORTABLE_TASK_SIDECAR_BYTES: u64 = 8 * 1024 * 1024;

pub fn max_portable_task_sidecar_bytes() -> Option<u64> {
    match std::env::var("OX_MAX_PORTABLE_SIDECAR_BYTES")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        Some(0) => None,
        Some(limit) => Some(limit),
        None => Some(MAX_PORTABLE_TASK_SIDECAR_BYTES),
    }
}

pub fn check_portable_task_sidecar_size(bytes: u64) -> std::io::Result<()> {
    if let Some(limit) = max_portable_task_sidecar_bytes()
        && bytes > limit
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Portable task bundle exceeds size limit.",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub plan: FileSpec,
    pub transcript: FileSpec,
    pub checkout: FileSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_task: Option<FileSpec>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub portable_task_has_memories: bool,
}

impl Manifest {
    pub fn sha256(&self) -> serde_json::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(self)?).into())
    }

    /// Return the 3-file legacy manifest representation whose serialized bytes and SHA-256
    /// are bit-for-bit identical to older OX releases that do not support `portable_task`.
    pub fn without_portable_task(&self) -> Self {
        Self {
            plan: self.plan.clone(),
            transcript: self.transcript.clone(),
            checkout: self.checkout.clone(),
            portable_task: None,
            portable_task_has_memories: false,
        }
    }
}
