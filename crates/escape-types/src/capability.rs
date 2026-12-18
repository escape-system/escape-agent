//! Capability broker vocabulary persisted in the mission ledger
//! (`docs/34-mission-runtime.md` §5.2, §7).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Dotted capability action strings understood by the single PDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CapabilityAction {
    /// Read files in the workspace.
    #[serde(rename = "fs.read")]
    FsRead,
    /// Search/glob files in the workspace.
    #[serde(rename = "fs.search")]
    FsSearch,
    /// Mutate workspace files.
    #[serde(rename = "fs.write")]
    FsWrite,
    /// Execute shell/process commands.
    #[serde(rename = "process.exec")]
    ProcessExec,
    /// Read-only git inspection.
    #[serde(rename = "git.read")]
    GitRead,
    /// Run verification commands/recipes.
    #[serde(rename = "verify")]
    Verify,
    /// Delegate work to subagents.
    #[serde(rename = "delegate")]
    Delegate,
    /// Deploy services from a workspace manifest.
    #[serde(rename = "deploy")]
    Deploy,
    /// Network access.
    #[serde(rename = "network")]
    Network,
}

impl CapabilityAction {
    /// Wire/dotted string stored in capability grants.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FsRead => "fs.read",
            Self::FsSearch => "fs.search",
            Self::FsWrite => "fs.write",
            Self::ProcessExec => "process.exec",
            Self::GitRead => "git.read",
            Self::Verify => "verify",
            Self::Delegate => "delegate",
            Self::Deploy => "deploy",
            Self::Network => "network",
        }
    }
}

impl FromStr for CapabilityAction {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "fs.read" => Ok(Self::FsRead),
            "fs.search" => Ok(Self::FsSearch),
            "fs.write" => Ok(Self::FsWrite),
            "process.exec" => Ok(Self::ProcessExec),
            "git.read" => Ok(Self::GitRead),
            "verify" => Ok(Self::Verify),
            "delegate" => Ok(Self::Delegate),
            "deploy" => Ok(Self::Deploy),
            "network" => Ok(Self::Network),
            other => Err(format!("unknown capability action {other:?}")),
        }
    }
}

/// One capability grant inside a mission capability profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrant {
    /// Dotted capability action (for example `fs.write` or `verify`).
    pub action: String,
    /// Optional path globs the grant is scoped to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// Optional command patterns the grant is scoped to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<String>>,
}

/// Mission capability profile persisted in `mission.capability_profile_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityProfile {
    /// Profile schema version (`1`).
    pub version: u32,
    /// Granted actions with optional scoping.
    pub grants: Vec<CapabilityGrant>,
    /// Protected path globs that remain denied even when granted.
    #[serde(rename = "protectedPaths", skip_serializing_if = "Option::is_none")]
    pub protected_paths: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_action_wire_strings_are_dotted() {
        for (action, wire) in [
            (CapabilityAction::FsRead, "fs.read"),
            (CapabilityAction::FsSearch, "fs.search"),
            (CapabilityAction::FsWrite, "fs.write"),
            (CapabilityAction::ProcessExec, "process.exec"),
            (CapabilityAction::GitRead, "git.read"),
            (CapabilityAction::Verify, "verify"),
            (CapabilityAction::Delegate, "delegate"),
            (CapabilityAction::Deploy, "deploy"),
            (CapabilityAction::Network, "network"),
        ] {
            assert_eq!(
                serde_json::to_value(action).unwrap(),
                serde_json::json!(wire)
            );
            assert_eq!(action.as_str(), wire);
            assert_eq!(wire.parse::<CapabilityAction>().unwrap(), action);
        }
        assert!("fs.delete".parse::<CapabilityAction>().is_err());
    }

    #[test]
    fn capability_profile_matches_the_wire_shape_and_omits_optionals() {
        let profile = CapabilityProfile {
            version: 1,
            grants: vec![CapabilityGrant {
                action: "fs.write".to_owned(),
                paths: Some(vec!["crates/**".to_owned()]),
                commands: None,
            }],
            protected_paths: None,
        };
        let json = serde_json::to_value(&profile).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "version": 1,
                "grants": [{
                    "action": "fs.write",
                    "paths": ["crates/**"]
                }]
            })
        );
        assert!(!json.to_string().contains("null"));
        let round_trip: CapabilityProfile = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, profile);

        let scoped = CapabilityProfile {
            protected_paths: Some(vec![".env".to_owned()]),
            grants: vec![CapabilityGrant {
                action: "process.exec".to_owned(),
                paths: None,
                commands: Some(vec!["cargo test*".to_owned()]),
            }],
            ..profile
        };
        let scoped_json = serde_json::to_value(&scoped).unwrap();
        assert_eq!(scoped_json["protectedPaths"], serde_json::json!([".env"]));
        assert_eq!(
            scoped_json["grants"][0]["commands"],
            serde_json::json!(["cargo test*"])
        );
        assert!(scoped_json["grants"][0].get("paths").is_none());
    }
}
