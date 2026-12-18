use escape_config::{Effect as ConfigEffect, PermissionRule, SessionFlags};
use escape_types::SessionInfo;
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

use super::instructions::{agent_is_primary, session_rules};

pub(in crate::turn) struct SessionPolicyContext {
    pub(in crate::turn) node: Option<escape_store::SessionNodeRow>,
    pub(in crate::turn) depth: u32,
    pub(in crate::turn) flags: SessionFlags,
    pub(in crate::turn) explicit_mode: Option<String>,
    pub(in crate::turn) is_primary_session: bool,
    pub(in crate::turn) root_restricted: bool,
    pub(in crate::turn) root_tools_mode: escape_config::RootToolsMode,
    pub(in crate::turn) can_spawn: bool,
    pub(in crate::turn) mode_role: crate::subagent::flags::ModeSessionRole,
}

impl SessionPolicyContext {
    pub(in crate::turn) fn is_coordinator(&self) -> bool {
        matches!(
            self.mode_role,
            crate::subagent::flags::ModeSessionRole::Coordinator
        )
    }

    pub(in crate::turn) fn primary_heavy_active(&self) -> bool {
        self.is_primary_session
            && self.flags.heavy.primary
            && self.root_tools_mode != escape_config::RootToolsMode::Orchestrator
    }
}

impl Runtime {
    pub(in crate::turn) async fn resolve_session_policy_context(
        &self,
        session: &str,
        info: &SessionInfo,
        agent_id: &str,
        session_rules: &[escape_config::PermissionRule],
        preloaded_node: Option<escape_store::SessionNodeRow>,
    ) -> Result<SessionPolicyContext, RuntimeError> {
        let node = match preloaded_node {
            Some(row) => Some(row),
            None => self.inner.config.store.session_node(session).await?,
        };
        let depth = node.as_ref().map_or(0, |row| row.depth);
        let (flags, explicit_mode) = crate::subagent::flags::session_flags_and_mode(
            self,
            session,
            info.metadata.as_ref(),
            node.as_ref().map(|row| row.root_id.as_str()),
        )
        .await;
        let is_primary = agent_is_primary(&self.inner.config.config, agent_id);
        let is_coordinator = node.as_ref().is_some_and(|n| n.role == "coordinator");
        let has_coordinator = info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("coordinatorID"))
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty());
        let is_primary_session = is_primary && node.as_ref().is_none_or(|n| n.role == "primary");
        let is_primary_root = depth == 0
            && node
                .as_ref()
                .is_none_or(|n| n.role == "primary" && n.peer_id.is_none());
        let root_tools_mode = if is_primary_root {
            flags.effective_root_tools()
        } else {
            escape_config::RootToolsMode::Full
        };
        let root_restricted = root_tools_mode != escape_config::RootToolsMode::Full;
        let can_spawn =
            self.effect(agent_id, session_rules, "subagent", "*") != escape_config::Effect::Deny;
        let mode_role = if is_primary_root {
            crate::subagent::flags::ModeSessionRole::PrimaryRoot
        } else if is_primary_session {
            crate::subagent::flags::ModeSessionRole::PrimaryChild
        } else if is_coordinator {
            crate::subagent::flags::ModeSessionRole::Coordinator
        } else if has_coordinator {
            crate::subagent::flags::ModeSessionRole::CoordinatedWorker
        } else {
            crate::subagent::flags::ModeSessionRole::Worker
        };
        Ok(SessionPolicyContext {
            node,
            depth,
            flags,
            explicit_mode,
            is_primary_session,
            root_restricted,
            root_tools_mode,
            can_spawn,
            mode_role,
        })
    }

    pub(crate) fn stored_session_effect(
        &self,
        info: &SessionInfo,
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let agent_id = info
            .agent
            .clone()
            .unwrap_or_else(|| self.inner.config.config.default_agent());
        self.effect(&agent_id, &session_rules(info), action, resource)
    }

    pub(in crate::turn) fn effect(
        &self,
        agent: &str,
        session_rules: &[PermissionRule],
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let mut effect = self
            .inner
            .config
            .config
            .evaluate(Some(agent), action, resource);
        for rule in session_rules {
            if escape_config::wildcard_match(action, &rule.action)
                && escape_config::wildcard_match(resource, &rule.resource)
            {
                effect = rule.effect;
            }
        }
        effect
    }
}
