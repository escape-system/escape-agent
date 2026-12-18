//! Safe deploy phase wire enum (`docs/34-mission-runtime.md` §6.2, §7.5, §9.5).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Lifecycle phase of one safe deploy run (`deploy_run.phase`).
///
/// Phases serialize as lowercase `snake_case`; terminal phases are absorbing
/// for a run (`succeeded`, `failed`, `rolled_back`, `rollback_failed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployPhase {
    /// Job accepted; preflight checks have not finished yet.
    Pending,
    /// Building or copying into an isolated staging directory.
    Staging,
    /// Artifact validated; digest recorded; live path still untouched.
    Staged,
    /// Backing up the previous target and atomically swapping the staged one.
    Swapping,
    /// Running optional service stop/start hooks.
    Restarting,
    /// Health gate and post-deploy verification recipes.
    Verifying,
    /// Deploy completed; the previous target is retained for rollback.
    Succeeded,
    /// Failure before any live-path mutation (live path untouched).
    Failed,
    /// Restoring the previous target after a later-phase failure.
    RollingBack,
    /// Rollback completed; the deploy job fails with the failing phase.
    RolledBack,
    /// Rollback itself failed; critical error surfaced in job and audit.
    RollbackFailed,
}

impl DeployPhase {
    /// Every phase in state-machine order.
    pub const ALL: [Self; 11] = [
        Self::Pending,
        Self::Staging,
        Self::Staged,
        Self::Swapping,
        Self::Restarting,
        Self::Verifying,
        Self::Succeeded,
        Self::Failed,
        Self::RollingBack,
        Self::RolledBack,
        Self::RollbackFailed,
    ];

    /// Non-terminal phases a crash recovery scan must consider open.
    pub const OPEN: [Self; 7] = [
        Self::Pending,
        Self::Staging,
        Self::Staged,
        Self::Swapping,
        Self::Restarting,
        Self::Verifying,
        Self::RollingBack,
    ];

    /// Wire/lowercase string stored in `deploy_run.phase` and emitted in events.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Staging => "staging",
            Self::Staged => "staged",
            Self::Swapping => "swapping",
            Self::Restarting => "restarting",
            Self::Verifying => "verifying",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::RollbackFailed => "rollback_failed",
        }
    }

    /// Whether the phase is absorbing (no further transitions for the run).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::RolledBack | Self::RollbackFailed
        )
    }

    /// Whether the phase is still in flight.
    #[must_use]
    pub const fn is_open(self) -> bool {
        !self.is_terminal()
    }
}

impl FromStr for DeployPhase {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(Self::Pending),
            "staging" => Ok(Self::Staging),
            "staged" => Ok(Self::Staged),
            "swapping" => Ok(Self::Swapping),
            "restarting" => Ok(Self::Restarting),
            "verifying" => Ok(Self::Verifying),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "rolling_back" => Ok(Self::RollingBack),
            "rolled_back" => Ok(Self::RolledBack),
            "rollback_failed" => Ok(Self::RollbackFailed),
            other => Err(format!("unknown deploy phase {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deploy_phase_wire_shape_and_terminal_helpers() {
        for (phase, wire) in [
            (DeployPhase::Pending, "pending"),
            (DeployPhase::Staging, "staging"),
            (DeployPhase::Staged, "staged"),
            (DeployPhase::Swapping, "swapping"),
            (DeployPhase::Restarting, "restarting"),
            (DeployPhase::Verifying, "verifying"),
            (DeployPhase::Succeeded, "succeeded"),
            (DeployPhase::Failed, "failed"),
            (DeployPhase::RollingBack, "rolling_back"),
            (DeployPhase::RolledBack, "rolled_back"),
            (DeployPhase::RollbackFailed, "rollback_failed"),
        ] {
            assert_eq!(
                serde_json::to_value(phase).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(phase.as_str(), wire);
            assert_eq!(wire.parse::<DeployPhase>().unwrap(), phase);
            assert_eq!(phase.is_terminal(), !phase.is_open());
        }
        assert_eq!(DeployPhase::ALL.len(), 11);
        assert_eq!(DeployPhase::OPEN.len(), 7);
        assert!(DeployPhase::OPEN.iter().all(|phase| phase.is_open()));
        assert!("bogus".parse::<DeployPhase>().is_err());
        assert!("rolling-back".parse::<DeployPhase>().is_err());
        assert!(DeployPhase::Succeeded.is_terminal());
        assert!(DeployPhase::Failed.is_terminal());
        assert!(DeployPhase::RolledBack.is_terminal());
        assert!(DeployPhase::RollbackFailed.is_terminal());
        assert!(!DeployPhase::RollingBack.is_terminal());
        assert!(DeployPhase::RollingBack.is_open());
        assert!(!DeployPhase::Pending.is_terminal());
    }
}
