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
    /// Completed without failing hard, but one or more optional verifiers
    /// (e.g. `cargo-deny`, `cargo-machete`, `cargo-nextest`) were unavailable
    /// or skipped. Never treated as `Passed`.
    Degraded,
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
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Taint-tracked verification receipt (inspired by `ohmyrust` `receipt.rs`).
///
/// Captures the toolchain/lockfile context plus skipped/degraded steps and
/// suppression counters so automated verification and session audit can detect
/// regressions (`untainted -> tainted`, added `#[allow]`, or newly skipped steps).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustc_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_lock_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_steps: Vec<String>,
    #[serde(default)]
    pub waived_count: u64,
    #[serde(default)]
    pub allow_attr_count: u64,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint_reasons: Vec<String>,
}

impl VerificationReceipt {
    /// Recompute `tainted` and `taint_reasons` honestly from step and counter fields.
    pub fn refresh_taint(&mut self) {
        let mut reasons = Vec::new();
        if !self.degraded_steps.is_empty() {
            reasons.push(format!("degraded_steps:{}", self.degraded_steps.len()));
        }
        if !self.skipped_steps.is_empty() {
            reasons.push(format!("skipped_steps:{}", self.skipped_steps.len()));
        }
        if self.waived_count > 0 {
            reasons.push(format!("waived:{}", self.waived_count));
        }
        if !self.failed_steps.is_empty() {
            reasons.push(format!("failed_steps:{}", self.failed_steps.len()));
        }
        self.tainted = !reasons.is_empty();
        self.taint_reasons = reasons;
    }

    /// Compare a baseline receipt against a newer head receipt and return any regressions.
    #[must_use]
    pub fn regressions_from(&self, head: &Self) -> Vec<String> {
        let mut regressions = Vec::new();
        if !head.failed_steps.is_empty() {
            regressions.push(format!(
                "head has {} failed step(s): {}",
                head.failed_steps.len(),
                head.failed_steps.join(", ")
            ));
        }
        if !self.tainted && head.tainted {
            regressions.push(format!(
                "receipt became tainted ({})",
                head.taint_reasons.join(", ")
            ));
        }
        if head.degraded_steps.len() > self.degraded_steps.len() {
            regressions.push(format!(
                "degraded steps increased {} -> {}",
                self.degraded_steps.len(),
                head.degraded_steps.len()
            ));
        }
        if head.skipped_steps.len() > self.skipped_steps.len() {
            regressions.push(format!(
                "skipped steps increased {} -> {}",
                self.skipped_steps.len(),
                head.skipped_steps.len()
            ));
        }
        if head.waived_count > self.waived_count {
            regressions.push(format!(
                "waived count increased {} -> {}",
                self.waived_count, head.waived_count
            ));
        }
        if head.allow_attr_count > self.allow_attr_count {
            regressions.push(format!(
                "allow attribute count increased {} -> {}",
                self.allow_attr_count, head.allow_attr_count
            ));
        }
        regressions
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
            (VerifyStatus::Degraded, "degraded"),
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

    #[test]
    fn verification_receipt_tracks_taint_and_regressions() {
        let mut base = VerificationReceipt {
            verified_steps: vec!["fmt".into(), "clippy".into()],
            allow_attr_count: 2,
            ..Default::default()
        };
        base.refresh_taint();
        assert!(!base.tainted);

        let mut head = VerificationReceipt {
            verified_steps: vec!["fmt".into()],
            degraded_steps: vec!["cargo-deny".into()],
            skipped_steps: vec!["cargo-machete".into()],
            waived_count: 1,
            allow_attr_count: 3,
            ..Default::default()
        };
        head.refresh_taint();
        assert!(head.tainted);

        let json = serde_json::to_value(&head).unwrap();
        assert!(json.get("gitHead").is_none(), "optional fields omitted");
        assert!(json.get("failedSteps").is_none(), "empty Vecs omitted");

        let regressions = base.regressions_from(&head);
        assert_eq!(regressions.len(), 5, "{regressions:?}");
        assert!(base.regressions_from(&base).is_empty());
    }
}
