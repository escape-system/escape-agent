//! Mission and plan-node lifecycle enums (`docs/34-mission-runtime.md` §5.1,
//! §9.2, §9.3).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Lifecycle state of a durable mission.
///
/// At most one `active` mission may exist per root session; terminal states
/// are absorbing and a follow-up opens a new mission epoch linked through
/// `parent_mission_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MissionStatus {
    /// Mission is running and accepts work.
    Active,
    /// Mission is paused and can be resumed.
    Paused,
    /// Mission is blocked on an external condition or failure.
    Blocked,
    /// Terminal success.
    Completed,
    /// Terminal failure.
    Failed,
    /// Terminal cancellation.
    Cancelled,
}

impl MissionStatus {
    /// Wire/lowercase string stored in the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the mission reached an absorbing terminal state.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Whether a transition from `self` to `next` is allowed.
    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Active => matches!(
                next,
                Self::Paused | Self::Blocked | Self::Completed | Self::Failed | Self::Cancelled
            ),
            Self::Paused => matches!(next, Self::Active | Self::Cancelled),
            Self::Blocked => matches!(next, Self::Active | Self::Failed | Self::Cancelled),
            Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}

impl FromStr for MissionStatus {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "blocked" => Ok(Self::Blocked),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("unknown mission status {other:?}")),
        }
    }
}

/// Lifecycle state of a node in a mission plan DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanNodeStatus {
    /// Not yet ready to start.
    Pending,
    /// Dependencies are satisfied and the node is ready.
    Ready,
    /// Work is in progress.
    InProgress,
    /// Blocked on a dependency or condition.
    Blocked,
    /// Completed successfully.
    Done,
    /// Completed with a failure.
    Failed,
    /// Cancelled before completion.
    Cancelled,
}

impl PlanNodeStatus {
    /// Wire `snake_case` string stored in the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for PlanNodeStatus {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(Self::Pending),
            "ready" => Ok(Self::Ready),
            "in_progress" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("unknown plan node status {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mission_status_wire_shape_and_transitions() {
        for (status, wire) in [
            (MissionStatus::Active, "active"),
            (MissionStatus::Paused, "paused"),
            (MissionStatus::Blocked, "blocked"),
            (MissionStatus::Completed, "completed"),
            (MissionStatus::Failed, "failed"),
            (MissionStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(status.as_str(), wire);
            assert_eq!(wire.parse::<MissionStatus>().unwrap(), status);
        }
        assert!("bogus".parse::<MissionStatus>().is_err());

        assert!(!MissionStatus::Active.is_terminal());
        assert!(!MissionStatus::Paused.is_terminal());
        assert!(!MissionStatus::Blocked.is_terminal());
        assert!(MissionStatus::Completed.is_terminal());
        assert!(MissionStatus::Failed.is_terminal());
        assert!(MissionStatus::Cancelled.is_terminal());

        let all = [
            MissionStatus::Active,
            MissionStatus::Paused,
            MissionStatus::Blocked,
            MissionStatus::Completed,
            MissionStatus::Failed,
            MissionStatus::Cancelled,
        ];
        for next in all {
            assert!(MissionStatus::Active.can_transition_to(next) || next == MissionStatus::Active);
            assert_eq!(
                MissionStatus::Paused.can_transition_to(next),
                matches!(next, MissionStatus::Active | MissionStatus::Cancelled)
            );
            assert_eq!(
                MissionStatus::Blocked.can_transition_to(next),
                matches!(
                    next,
                    MissionStatus::Active | MissionStatus::Failed | MissionStatus::Cancelled
                )
            );
            if MissionStatus::Active.can_transition_to(next) {
                assert!(matches!(
                    next,
                    MissionStatus::Paused
                        | MissionStatus::Blocked
                        | MissionStatus::Completed
                        | MissionStatus::Failed
                        | MissionStatus::Cancelled
                ));
            }
        }
        for terminal in [
            MissionStatus::Completed,
            MissionStatus::Failed,
            MissionStatus::Cancelled,
        ] {
            for next in all {
                assert!(!terminal.can_transition_to(next));
            }
        }
    }

    #[test]
    fn plan_node_status_wire_shape() {
        for (status, wire) in [
            (PlanNodeStatus::Pending, "pending"),
            (PlanNodeStatus::Ready, "ready"),
            (PlanNodeStatus::InProgress, "in_progress"),
            (PlanNodeStatus::Blocked, "blocked"),
            (PlanNodeStatus::Done, "done"),
            (PlanNodeStatus::Failed, "failed"),
            (PlanNodeStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(status.as_str(), wire);
            assert_eq!(wire.parse::<PlanNodeStatus>().unwrap(), status);
        }
        assert!("in-progress".parse::<PlanNodeStatus>().is_err());
    }
}
