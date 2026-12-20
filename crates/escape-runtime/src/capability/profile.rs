//! Ledger-derived effective mission capability profile computation
//! (`docs/34-mission-runtime.md` §5.2.1).

use std::collections::HashMap;

use escape_config::SessionFlags;
use escape_store::MissionEventRow;
use escape_types::CapabilityProfile;
use escape_types::payload::MissionCapabilityDelegated;
use serde_json::Value;

use crate::mission::default_capability_profile;
use crate::runtime::{Runtime, RuntimeError};

use super::manifest::WorkspaceManifestPolicy;
use super::types::{CapabilityDelegationLayer, EffectiveCapabilityProfile};

fn agent_mode_is_subagent(config: &escape_config::ConfigService, agent_id: &str) -> bool {
    config
        .agent(agent_id)
        .and_then(|agent| {
            agent
                .get("mode")
                .and_then(Value::as_str)
                .map(|mode| mode == "subagent")
        })
        .unwrap_or(false)
}

impl Runtime {
    /// Computes the effective capability profile for a session from the mission
    /// ledger: active mission profile ∩ explicit delegations along the session's
    /// ancestor chain (last `mission.capability.delegated` event per session).
    pub async fn effective_capability_profile(
        &self,
        session_id: &str,
    ) -> Result<EffectiveCapabilityProfile, RuntimeError> {
        self.effective_capability_profile_for_agent(session_id, None)
            .await
    }

    /// Same as [`Self::effective_capability_profile`] with a known agent id
    /// (avoids re-reading the session row on hot paths).
    pub async fn effective_capability_profile_for_agent(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> Result<EffectiveCapabilityProfile, RuntimeError> {
        let store = &self.inner.config.store;
        let node = store.session_node(session_id).await?;
        let root = node
            .as_ref()
            .map_or_else(|| session_id.to_owned(), |row| row.root_id.clone());
        let resolved_agent = match agent_id {
            Some(id) => id.to_owned(),
            None => node.as_ref().map_or_else(
                || self.inner.config.config.default_agent(),
                |row| row.agent.clone(),
            ),
        };
        let is_primary = !agent_mode_is_subagent(&self.inner.config.config, &resolved_agent)
            && node.as_ref().is_none_or(|row| row.role == "primary");
        let workspace = self.workspace_policy_for_session(session_id).await;
        let mission = store.active_mission(&root).await?;
        let Some(mission) = mission else {
            return Ok(EffectiveCapabilityProfile::new(
                session_id,
                &root,
                None,
                default_capability_profile(),
                Vec::new(),
                false,
                is_primary,
            )
            .with_workspace_policy(workspace));
        };
        let base: CapabilityProfile =
            match serde_json::from_value::<CapabilityProfile>(mission.capability_profile.clone()) {
                Ok(profile) => profile,
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        mission = %mission.id,
                        %error,
                        "mission capability profile is malformed; falling back to default profile"
                    );
                    default_capability_profile()
                }
            };
        let delegations = self.delegation_events(&mission.id).await?.into_iter().fold(
            HashMap::<(String, String), (Option<String>, Vec<escape_types::CapabilityGrant>)>::new(
            ),
            |mut acc, payload| {
                acc.insert(
                    (payload.mission_id, payload.session_id),
                    (payload.source_session_id, payload.grants),
                );
                acc
            },
        );
        let chain = self.ancestor_chain(session_id).await?;
        let mut layers = Vec::new();
        for sid in chain {
            if let Some((source_session_id, grants)) =
                delegations.get(&(mission.id.clone(), sid.clone()))
            {
                layers.push(CapabilityDelegationLayer {
                    session_id: sid,
                    source_session_id: source_session_id.clone(),
                    grants: grants.clone(),
                });
            }
        }
        Ok(EffectiveCapabilityProfile::new(
            session_id,
            &root,
            Some(mission.id),
            base,
            layers,
            true,
            is_primary,
        )
        .with_workspace_policy(workspace))
    }

    /// Loads the workspace manifest discovered from the session directory and
    /// converts its live/protected paths, DB patterns and services into the
    /// effective policy. Invalid manifests fail closed for mutating/exec/deploy
    /// actions (read-only core inspection stays allowed so the manifest can be
    /// inspected and repaired).
    async fn workspace_policy_for_session(&self, session_id: &str) -> WorkspaceManifestPolicy {
        let directory = self.resolve_session_directory(session_id).await;
        match escape_config::load_workspace_manifest(&directory) {
            Ok(manifest) => WorkspaceManifestPolicy::from_manifest(&manifest),
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    directory = %directory,
                    %error,
                    "workspace manifest is invalid; failing closed for mutating/exec/deploy actions"
                );
                WorkspaceManifestPolicy {
                    invalid_reason: Some(error.to_string()),
                    ..WorkspaceManifestPolicy::default()
                }
            }
        }
    }

    async fn delegation_events(
        &self,
        mission_id: &str,
    ) -> Result<Vec<MissionCapabilityDelegated>, RuntimeError> {
        let store = &self.inner.config.store;
        let mut after_seq = 0i64;
        let mut payloads = Vec::new();
        for _ in 0..8 {
            let events: Vec<MissionEventRow> =
                store.mission_events(mission_id, after_seq, 500).await?;
            if events.is_empty() {
                break;
            }
            let last = events.last().map_or(after_seq, |event| event.seq);
            for event in events {
                if event.kind != "mission.capability.delegated" {
                    continue;
                }
                if let Ok(payload) =
                    serde_json::from_value::<MissionCapabilityDelegated>(event.data)
                    && payload.mission_id == mission_id
                {
                    payloads.push(payload);
                }
            }
            if last <= after_seq {
                break;
            }
            after_seq = last;
        }
        Ok(payloads)
    }

    async fn ancestor_chain(&self, session_id: &str) -> Result<Vec<String>, RuntimeError> {
        let store = &self.inner.config.store;
        let mut chain = vec![session_id.to_owned()];
        let mut cursor = session_id.to_owned();
        for _ in 0..64 {
            let Some(node) = store.session_node(&cursor).await? else {
                break;
            };
            let Some(parent) = node.peer_id.or(node.parent_id) else {
                break;
            };
            if parent == cursor || chain.contains(&parent) {
                break;
            }
            chain.push(parent.clone());
            cursor = parent;
        }
        chain.reverse();
        Ok(chain)
    }
}

/// Root-session effective tool policy (`Full` for non-root or unrestricted sessions).
pub(crate) async fn root_tools_mode_for(
    runtime: &Runtime,
    session_id: &str,
    flags: SessionFlags,
) -> escape_config::RootToolsMode {
    let mode = flags.effective_root_tools();
    if mode == escape_config::RootToolsMode::Full {
        return escape_config::RootToolsMode::Full;
    }
    let node = runtime
        .inner
        .config
        .store
        .session_node(session_id)
        .await
        .ok()
        .flatten();
    let depth = node.as_ref().map_or(0, |row| row.depth);
    let is_primary_root = depth == 0
        && node
            .as_ref()
            .is_none_or(|row| row.role == "primary" && row.peer_id.is_none());
    if is_primary_root {
        mode
    } else {
        escape_config::RootToolsMode::Full
    }
}

/// Root-session Complex side-effect restriction flag for `session_id`.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) async fn root_restricted_for(
    runtime: &Runtime,
    session_id: &str,
    flags: SessionFlags,
) -> bool {
    root_tools_mode_for(runtime, session_id, flags).await != escape_config::RootToolsMode::Full
}

/// Loads the effective profile for policy adapters, falling back to the
/// default full profile if the store query fails (logged).
pub(crate) async fn load_profile_or_default(
    runtime: &Runtime,
    session_id: &str,
    agent_id: &str,
) -> EffectiveCapabilityProfile {
    match runtime
        .effective_capability_profile_for_agent(session_id, Some(agent_id))
        .await
    {
        Ok(profile) => profile,
        Err(error) => {
            tracing::warn!(
                session = %session_id,
                %error,
                "could not compute effective capability profile; using default"
            );
            EffectiveCapabilityProfile::new(
                session_id,
                session_id,
                None,
                default_capability_profile(),
                Vec::new(),
                false,
                true,
            )
        }
    }
}

/// Loads the effective profile for `session_id`, synchronously usable by
/// callers that already resolved the session id.
pub(crate) async fn profile_for_session(
    runtime: &Runtime,
    session_id: &str,
    agent_id: Option<&str>,
) -> EffectiveCapabilityProfile {
    let default_agent = runtime.inner.config.config.default_agent();
    let agent = agent_id.unwrap_or(default_agent.as_str());
    load_profile_or_default(runtime, session_id, agent).await
}
