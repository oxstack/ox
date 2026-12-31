//! File boundary shared by the move sender and authenticated staging receiver.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PLAN: &str = "plan.json";
pub const TRANSCRIPT: &str = "transcript.archive";
pub const CHECKOUT: &str = "checkout.bundle";
pub const PORTABLE_TASK: &str = "portable-task-v1.json";
pub const PORTABLE_MOVE_CAPABILITY: &str = "portable_task_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub plan: FileSpec,
    pub transcript: FileSpec,
    pub checkout: FileSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_task: Option<FileSpec>,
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
        }
    }
}
