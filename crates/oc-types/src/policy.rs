//! Structured policy denial wire types (`docs/34-mission-runtime.md` §4.5, §8).
//!
//! Denials carry a stable reason code plus an allowed alternative so callers
//! and the UI can explain what to do instead of only reporting a refusal.

use serde::{Deserialize, Serialize};

/// Remedy offered alongside a policy denial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAlternative {
    /// `tool`, `delegate`, `permission` or `none`.
    pub kind: String,
    /// Human-readable explanation of the alternative.
    pub description: String,
    /// Suggested tool name for a `tool` alternative.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Suggested agent id for a `delegate` alternative.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl PolicyAlternative {
    /// An alternative that names a substitute tool.
    #[must_use]
    pub fn tool(tool: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            kind: "tool".to_owned(),
            description: description.into(),
            tool: Some(tool.into()),
            agent: None,
        }
    }

    /// An alternative that delegates the work to another agent.
    #[must_use]
    pub fn delegate(agent: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            kind: "delegate".to_owned(),
            description: description.into(),
            tool: None,
            agent: Some(agent.into()),
        }
    }

    /// An alternative that asks the user to grant a permission.
    #[must_use]
    pub fn permission(description: impl Into<String>) -> Self {
        Self {
            kind: "permission".to_owned(),
            description: description.into(),
            tool: None,
            agent: None,
        }
    }

    /// No alternative exists (for example for protected credential artifacts).
    #[must_use]
    pub fn none(description: impl Into<String>) -> Self {
        Self {
            kind: "none".to_owned(),
            description: description.into(),
            tool: None,
            agent: None,
        }
    }
}

/// Structured denial attached to a failed tool part (`metadata.policy`) and
/// published as the durable `policy.denied` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDenial {
    /// Stable reason code, for example `protected_artifact` or
    /// `complex_side_effect_denied`.
    #[serde(rename = "reasonCode")]
    pub reason_code: String,
    /// Denied action, for example `fs.read`, `fs.write` or `process.exec`.
    pub action: String,
    /// Resource the action targeted.
    pub resource: String,
    /// Tool that was attempted, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Allowed alternative, if any.
    pub alternative: PolicyAlternative,
    /// Model- and user-visible explanation.
    pub message: String,
    /// Policy source, for example `sandbox`, `capability_profile` or `builtin`.
    pub source: String,
}

impl PolicyDenial {
    /// Builds a denial with no tool recorded.
    #[must_use]
    pub fn new(
        reason_code: impl Into<String>,
        action: impl Into<String>,
        resource: impl Into<String>,
        alternative: PolicyAlternative,
        message: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            reason_code: reason_code.into(),
            action: action.into(),
            resource: resource.into(),
            tool: None,
            alternative,
            message: message.into(),
            source: source.into(),
        }
    }

    /// Records the tool that attempted the denied action.
    #[must_use]
    pub fn with_tool(mut self, tool: impl Into<String>) -> Self {
        self.tool = Some(tool.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_denial_matches_the_wire_shape_and_omits_optionals() {
        let denial = PolicyDenial::new(
            "protected_artifact",
            "fs.read",
            "/home/user/.ssh/id_rsa",
            PolicyAlternative::none("Protected credential artifacts cannot be accessed by tools."),
            "Blocked by deterministic pre_tool_use policy",
            "sandbox",
        )
        .with_tool("read");
        let json = serde_json::to_value(&denial).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "reasonCode": "protected_artifact",
                "action": "fs.read",
                "resource": "/home/user/.ssh/id_rsa",
                "tool": "read",
                "alternative": {
                    "kind": "none",
                    "description": "Protected credential artifacts cannot be accessed by tools."
                },
                "message": "Blocked by deterministic pre_tool_use policy",
                "source": "sandbox"
            })
        );
        assert!(!json.to_string().contains("null"));
        let round_trip: PolicyDenial = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, denial);

        let without_tool = PolicyDenial {
            tool: None,
            ..denial
        };
        let json = serde_json::to_value(&without_tool).unwrap();
        assert!(json.get("tool").is_none());
        assert!(!json.to_string().contains("null"));
    }

    #[test]
    fn policy_alternative_builders_match_contract_kinds() {
        let tool = PolicyAlternative::tool("code_intel", "Use structured search");
        assert_eq!(tool.kind, "tool");
        assert_eq!(tool.tool.as_deref(), Some("code_intel"));
        assert!(tool.agent.is_none());

        let delegate = PolicyAlternative::delegate("organizer", "Delegate the edit");
        assert_eq!(delegate.kind, "delegate");
        assert_eq!(delegate.agent.as_deref(), Some("organizer"));
        assert!(delegate.tool.is_none());

        assert_eq!(
            PolicyAlternative::permission("Ask the user").kind,
            "permission"
        );
        assert_eq!(PolicyAlternative::none("No alternative").kind, "none");
    }
}
