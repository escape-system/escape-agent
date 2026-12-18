//! Verification wire enums shared by events, ledger rows and HTTP surfaces
//! (`docs/34-mission-runtime.md` §4.3, §7.5).

use serde::{Deserialize, Serialize};

/// Coverage scope of a verification record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyScope {
    /// The whole repository.
    Root,
    /// A path subtree.
    Subtree,
    /// An explicit list of paths/globs.
    Paths,
}

impl VerifyScope {
    /// Wire/lowercase string form stored in the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Subtree => "subtree",
            Self::Paths => "paths",
        }
    }
}

/// Lifecycle/outcome status of a verification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyStatus {
    /// Queued for async execution (P1).
    Queued,
    /// Currently running (P1).
    Running,
    /// Completed successfully.
    Passed,
    /// Completed with a failure exit/result.
    Failed,
    /// Timed out.
    Timeout,
    /// Cancelled before completion.
    Cancelled,
}

impl VerifyStatus {
    /// Wire/lowercase string form stored in the ledger.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_enums_serialize_lowercase() {
        for (scope, wire) in [
            (VerifyScope::Root, "root"),
            (VerifyScope::Subtree, "subtree"),
            (VerifyScope::Paths, "paths"),
        ] {
            assert_eq!(
                serde_json::to_value(scope).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(scope.as_str(), wire);
            let parsed: VerifyScope = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, scope);
        }
        for (status, wire) in [
            (VerifyStatus::Queued, "queued"),
            (VerifyStatus::Running, "running"),
            (VerifyStatus::Passed, "passed"),
            (VerifyStatus::Failed, "failed"),
            (VerifyStatus::Timeout, "timeout"),
            (VerifyStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(status.as_str(), wire);
            let parsed: VerifyStatus = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, status);
        }
    }
}
