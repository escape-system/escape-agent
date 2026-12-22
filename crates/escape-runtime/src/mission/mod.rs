//! Durable Mission/Work Ledger runtime service (`docs/34-mission-runtime.md`
//! §5.1, §7.3, §9.2, §9.3).
//!
//! One active [`MissionRow`] exists per root session. Missions are created on
//! turn/tool start, transitioned through the frozen state machine and mirrored
//! into the durable `mission_event` ledger. Plan nodes form a DAG validated by
//! `escape-store`; checkpoints serialize the typed mission state for recovery.

pub mod anti_cheat;
mod checkpoint_state;
mod events;
mod lifecycle;
mod mutation;
mod plan;
mod waits;

pub use anti_cheat::{
    ClearanceCheck, ClearanceEvidence, case_id_hash, file_sha256_hex, verify_clearance,
    verify_unchanged_hashes,
};
pub(crate) use mutation::record_mutation_group;

use escape_types::{CapabilityAction, CapabilityGrant, CapabilityProfile};
use serde_json::{Value, json};

/// Default capability profile granted to a new mission epoch: every capability
/// action with full workspace scope and no additional protected paths.
#[must_use]
pub fn default_capability_profile() -> CapabilityProfile {
    let actions = [
        CapabilityAction::FsRead,
        CapabilityAction::FsSearch,
        CapabilityAction::FsWrite,
        CapabilityAction::ProcessExec,
        CapabilityAction::GitRead,
        CapabilityAction::Verify,
        CapabilityAction::Delegate,
        CapabilityAction::Deploy,
        CapabilityAction::Network,
    ];
    CapabilityProfile {
        version: 1,
        grants: actions
            .into_iter()
            .map(|action| CapabilityGrant {
                action: action.as_str().to_owned(),
                paths: None,
                commands: None,
            })
            .collect(),
        protected_paths: None,
    }
}

/// Default mission budget JSON: two automatic step-budget extensions.
#[must_use]
pub fn default_budget() -> Value {
    json!({ "maxAutoExtensions": 2 })
}

/// Derived per-repository unverified state from the durable verification and
/// mutation ledgers. Used by checkpoints and the mission HTTP surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionRepoState {
    /// Repository root (absolute normalized path).
    pub repo_root: String,
    /// Deterministic snapshot hash of the dirty code files.
    pub snapshot_hash: String,
    /// Every mutated code file in the repository.
    pub dirty_files: Vec<String>,
    /// Files not yet covered by a passing verification at the snapshot.
    pub unverified_files: Vec<String>,
    /// Unsuperseded failed verification signatures.
    pub failed_verifications: Vec<String>,
}
