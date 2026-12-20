//! Effective capability-profile types and profile-level authorization checks
//! (`docs/34-mission-runtime.md` §5.2.1).

use escape_config::{PermissionRule, SessionFlags};
use escape_types::{CapabilityAction, CapabilityGrant, CapabilityProfile, PolicyDenial};
use serde_json::Value;

use crate::mission::default_capability_profile;

use super::manifest::WorkspaceManifestPolicy;

/// Actions that primary sessions can never lose to Complex/role/flag/profile.
pub const CORE_ACTIONS: [CapabilityAction; 5] = [
    CapabilityAction::FsRead,
    CapabilityAction::FsSearch,
    CapabilityAction::GitRead,
    CapabilityAction::Verify,
    CapabilityAction::Delegate,
];

/// True for the primary-preserved core capability actions.
#[must_use]
pub fn is_core_action(action: CapabilityAction) -> bool {
    CORE_ACTIONS.contains(&action)
}

/// Parses a dotted capability action string.
#[must_use]
pub fn parse_action(raw: &str) -> Option<CapabilityAction> {
    raw.parse::<CapabilityAction>().ok()
}

/// Explicit capability delegation recorded in the ledger for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDelegationLayer {
    pub session_id: String,
    pub source_session_id: Option<String>,
    pub grants: Vec<CapabilityGrant>,
}

/// Effective mission capability profile for one session, derived from the
/// mission ledger (`capability_profile_json` + `mission.capability.delegated`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveCapabilityProfile {
    pub session_id: String,
    pub root_session_id: String,
    pub mission_id: Option<String>,
    pub base: CapabilityProfile,
    pub layers: Vec<CapabilityDelegationLayer>,
    /// Synthesized intersection of base + layers for listing/debugging.
    pub grants: Vec<CapabilityGrant>,
    pub protected_paths: Vec<String>,
    /// Workspace manifest live/protected paths, DB patterns and deploy services.
    pub workspace: WorkspaceManifestPolicy,
    pub has_mission: bool,
    /// True for primary agents on a primary/root session (core exemption).
    pub is_primary: bool,
}

/// One parsed capability requirement derived from tool arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityIntent {
    pub action: CapabilityAction,
    pub resource: String,
    pub path: Option<String>,
    pub command: Option<String>,
}

impl CapabilityIntent {
    #[must_use]
    pub fn new(
        action: CapabilityAction,
        resource: impl Into<String>,
        path: Option<String>,
        command: Option<String>,
    ) -> Self {
        Self {
            action,
            resource: resource.into(),
            path,
            command,
        }
    }
}

/// Why the profile rejected an intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityDenial {
    MissingAction(CapabilityAction),
    OutOfScope(CapabilityAction, String),
    DeployUnavailable,
    ProtectedPath(String),
    /// Manifest live/protected path (ordinary side-effect denied).
    LivePathProtected(String),
    /// `.escape-agent/workspace.json` failed to parse/validate (fail-closed for side effects).
    InvalidManifest(String),
}

impl CapabilityDenial {
    /// Model-visible base message (before the P0 reason suffix).
    #[must_use]
    pub fn message(&self, action: CapabilityAction, resource: &str) -> String {
        match self {
            Self::MissingAction(_) => format!(
                "Action `{}` on `{resource}` is not in the mission capability profile.",
                action.as_str()
            ),
            Self::OutOfScope(_, scope) => format!(
                "Action `{}` on `{resource}` is outside the delegated mission capability scope ({scope}).",
                action.as_str()
            ),
            Self::DeployUnavailable => format!(
                "Action `{}` on `{resource}` is denied: deploy requires a configured workspace manifest service (no manifest service is present).",
                action.as_str()
            ),
            Self::ProtectedPath(path) => format!(
                "Action `{}` on `{resource}` is denied: `{path}` is protected by the mission capability profile.",
                action.as_str()
            ),
            Self::LivePathProtected(path) => format!(
                "Action `{}` on `{resource}` is denied: `{path}` is a workspace live or protected path; only a deploy job may modify it.",
                action.as_str()
            ),
            Self::InvalidManifest(reason) => format!(
                "Action `{}` on `{resource}` is denied: workspace manifest `.escape-agent/workspace.json` is invalid ({reason}); mutating, exec, and deploy actions fail closed until it is repaired.",
                action.as_str()
            ),
        }
    }
}

/// Rule/action context passed to the single PDP.
#[derive(Debug)]
pub struct PolicyContext<'a> {
    pub config: &'a escape_config::ConfigService,
    pub directory: &'a str,
    pub agent_id: &'a str,
    pub session_rules: &'a [PermissionRule],
    pub flags: SessionFlags,
    pub root_restricted: bool,
    pub root_tools_mode: escape_config::RootToolsMode,
    pub profile: &'a EffectiveCapabilityProfile,
}

/// The PDP verdict for one tool call.
#[derive(Debug, Clone)]
pub enum PdpDecision {
    Allow,
    /// External paths and action checks whose rule effect is `Ask`.
    Ask {
        external: Vec<String>,
        checks: Vec<(String, String)>,
    },
    Deny(PolicyDenial),
}

impl EffectiveCapabilityProfile {
    /// Default full-workspace profile used when no mission row exists yet.
    #[must_use]
    pub fn default_for(session_id: &str) -> Self {
        Self::new(
            session_id,
            session_id,
            None,
            default_capability_profile(),
            Vec::new(),
            false,
            true,
        )
    }

    #[must_use]
    pub fn new(
        session_id: &str,
        root_session_id: &str,
        mission_id: Option<String>,
        base: CapabilityProfile,
        layers: Vec<CapabilityDelegationLayer>,
        has_mission: bool,
        is_primary: bool,
    ) -> Self {
        let protected_paths = base.protected_paths.clone().unwrap_or_default();
        let grants = synthesize_grants(&base, &layers);
        Self {
            session_id: session_id.to_owned(),
            root_session_id: root_session_id.to_owned(),
            mission_id,
            base,
            layers,
            grants,
            protected_paths,
            workspace: WorkspaceManifestPolicy::default(),
            has_mission,
            is_primary,
        }
    }

    /// Attaches the workspace manifest policy (live/protected paths, DB
    /// patterns and deploy services).
    #[must_use]
    pub fn with_workspace_policy(mut self, workspace: WorkspaceManifestPolicy) -> Self {
        self.workspace = workspace;
        self
    }

    /// True when every action is granted unbounded with no delegations or
    /// protected paths (used to keep default prompts/ACP sessions unchanged).
    #[must_use]
    pub fn is_unrestricted(&self) -> bool {
        self.layers.is_empty()
            && self.protected_paths.is_empty()
            && !self.workspace.has_path_restrictions()
            && CORE_ACTIONS.iter().all(|action| {
                let expected = action.as_str();
                self.base.grants.iter().any(|grant| {
                    grant.action == expected && grant.paths.is_none() && grant.commands.is_none()
                })
            })
            && [
                CapabilityAction::FsWrite,
                CapabilityAction::ProcessExec,
                CapabilityAction::Deploy,
                CapabilityAction::Network,
            ]
            .iter()
            .all(|action| {
                let expected = action.as_str();
                self.base.grants.iter().any(|grant| {
                    grant.action == expected && grant.paths.is_none() && grant.commands.is_none()
                })
            })
    }

    /// Whether this profile holds `action` (ignoring scope); used to validate
    /// delegation grants against the caller's capabilities.
    #[must_use]
    pub fn holds_action(&self, action: CapabilityAction) -> bool {
        if self.is_primary && is_core_action(action) {
            return true;
        }
        let expected = action.as_str();
        let base_has = self
            .base
            .grants
            .iter()
            .any(|grant| grant.action == expected || grant.action == "*");
        base_has
            && self.layers.iter().all(|layer| {
                layer
                    .grants
                    .iter()
                    .any(|grant| grant.action == expected || grant.action == "*")
            })
    }

    /// Checks one parsed intent against the profile (and protected paths).
    pub fn check_intent(
        &self,
        directory: &str,
        intent: &CapabilityIntent,
    ) -> Result<(), CapabilityDenial> {
        if self.is_primary && is_core_action(intent.action) {
            return Ok(());
        }
        if !grants_allow(&self.base.grants, directory, intent) {
            let granted_anywhere = self
                .base
                .grants
                .iter()
                .any(|grant| grant_matches_action(grant, intent.action));
            return Err(if granted_anywhere {
                CapabilityDenial::OutOfScope(
                    intent.action,
                    format!("mission profile scope for {}", intent.action.as_str()),
                )
            } else {
                CapabilityDenial::MissingAction(intent.action)
            });
        }
        for layer in &self.layers {
            if !grants_allow(&layer.grants, directory, intent) {
                let granted = layer
                    .grants
                    .iter()
                    .any(|grant| grant_matches_action(grant, intent.action));
                return Err(if granted {
                    CapabilityDenial::OutOfScope(
                        intent.action,
                        format!("delegation for session {}", layer.session_id),
                    )
                } else {
                    CapabilityDenial::MissingAction(intent.action)
                });
            }
        }
        if let Some(reason) = &self.workspace.invalid_reason
            && (is_side_effect_action(intent.action) || intent.action == CapabilityAction::Deploy)
        {
            return Err(CapabilityDenial::InvalidManifest(reason.clone()));
        }
        if intent.action == CapabilityAction::Deploy {
            if self.workspace.has_service() {
                return Ok(());
            }
            return Err(CapabilityDenial::DeployUnavailable);
        }
        if let Some(path) = &intent.path
            && !self.protected_paths.is_empty()
            && escape_tools::capability::path_matches_any(directory, path, &self.protected_paths)
        {
            return Err(CapabilityDenial::ProtectedPath(path.clone()));
        }
        if is_side_effect_action(intent.action)
            && let Some(path) = &intent.path
            && self.workspace.matches_protected_path(directory, path)
        {
            return Err(CapabilityDenial::LivePathProtected(path.clone()));
        }
        Ok(())
    }
}

fn is_side_effect_action(action: CapabilityAction) -> bool {
    matches!(
        action,
        CapabilityAction::FsWrite | CapabilityAction::ProcessExec
    )
}

fn grant_matches_action(grant: &CapabilityGrant, action: CapabilityAction) -> bool {
    grant.action == action.as_str() || grant.action == "*"
}

fn grants_allow(grants: &[CapabilityGrant], directory: &str, intent: &CapabilityIntent) -> bool {
    grants.iter().any(|grant| {
        if !grant_matches_action(grant, intent.action) {
            return false;
        }
        let path_ok = match (&grant.paths, &intent.path) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(patterns), Some(path)) => {
                escape_tools::capability::path_matches_any(directory, path, patterns)
            }
        };
        if !path_ok {
            return false;
        }
        match (&grant.commands, &intent.command) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(patterns), Some(command)) => patterns.iter().any(|pattern| {
                escape_config::wildcard_match(command, pattern)
                    || escape_config::wildcard_match(intent.resource.as_str(), pattern)
            }),
        }
    })
}

fn synthesize_grants(
    base: &CapabilityProfile,
    layers: &[CapabilityDelegationLayer],
) -> Vec<CapabilityGrant> {
    if layers.is_empty() {
        return base.grants.clone();
    }
    let mut out = Vec::new();
    for action in [
        CapabilityAction::FsRead,
        CapabilityAction::FsSearch,
        CapabilityAction::FsWrite,
        CapabilityAction::ProcessExec,
        CapabilityAction::GitRead,
        CapabilityAction::Verify,
        CapabilityAction::Delegate,
        CapabilityAction::Deploy,
        CapabilityAction::Network,
    ] {
        let mut sources: Vec<Vec<CapabilityGrant>> = Vec::new();
        let base_grants: Vec<CapabilityGrant> = base
            .grants
            .iter()
            .filter(|g| grant_matches_action(g, action))
            .cloned()
            .collect();
        if base_grants.is_empty() {
            continue;
        }
        sources.push(base_grants);
        let mut present = true;
        for layer in layers {
            let layer_grants: Vec<CapabilityGrant> = layer
                .grants
                .iter()
                .filter(|g| grant_matches_action(g, action))
                .cloned()
                .collect();
            if layer_grants.is_empty() {
                present = false;
                break;
            }
            sources.push(layer_grants);
        }
        if !present {
            continue;
        }
        let paths = sources
            .iter()
            .rev()
            .flat_map(|grants| grants.iter())
            .find_map(|grant| grant.paths.clone());
        let commands = sources
            .iter()
            .rev()
            .flat_map(|grants| grants.iter())
            .find_map(|grant| grant.commands.clone());
        out.push(CapabilityGrant {
            action: action.as_str().to_owned(),
            paths,
            commands,
        });
    }
    out
}

/// Profile JSON stored in the ACP system-append marker.
#[must_use]
pub fn profile_wire_json(profile: &EffectiveCapabilityProfile) -> Value {
    let wire = CapabilityProfile {
        version: profile.base.version,
        grants: profile.grants.clone(),
        protected_paths: (!profile.protected_paths.is_empty())
            .then(|| profile.protected_paths.clone()),
    };
    serde_json::json!({
        "profile": wire,
        "primary": profile.is_primary,
    })
}

/// Parses the profile JSON out of an ACP marker payload.
#[must_use]
pub fn profile_from_wire_json(value: &Value) -> Option<(CapabilityProfile, bool)> {
    let profile: CapabilityProfile = serde_json::from_value(value.get("profile")?.clone()).ok()?;
    let primary = value
        .get("primary")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some((profile, primary))
}
