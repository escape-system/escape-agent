//! Agent selection and permission evaluation.

use serde_json::Value;

use crate::ConfigService;
use crate::agents::{AgentState, normalize_agent_id};
use crate::permissions::{Effect, PermissionRule, ShellSearchPolicy, evaluate_rules_with_default};

impl ConfigService {
    /// Built-in and configured agents as wire `Agent.Info` objects, with the
    /// selected default agent first.
    #[must_use]
    pub fn agents(&self) -> Vec<Value> {
        let snap = self.snapshot();
        let mut values = Vec::with_capacity(snap.agents.len());
        if let Some(agent) = snap
            .agents
            .iter()
            .find(|agent| agent.id == snap.default_agent)
        {
            values.push(agent.to_value());
        }
        for agent in &snap.agents {
            if agent.id != snap.default_agent {
                values.push(agent.to_value());
            }
        }
        values
    }

    #[must_use]
    pub fn agent(&self, id: &str) -> Option<Value> {
        let snap = self.snapshot();
        snap.agents
            .iter()
            .find(|agent| agent.id == id)
            .map(AgentState::to_value)
    }

    /// Document-level permission rules in load order.
    #[must_use]
    pub fn permissions(&self) -> Vec<PermissionRule> {
        self.snapshot().permissions.clone()
    }

    /// Configured fallback effect when no permission rule matches (`allow` by default).
    #[must_use]
    pub fn default_permission_effect(&self) -> Effect {
        self.snapshot().default_permission_effect
    }

    /// Configured shell file/search utility policy (`allow` by default).
    #[must_use]
    pub fn shell_search_policy(&self) -> ShellSearchPolicy {
        self.snapshot().tools.shell_search_policy
    }

    /// Evaluate an action against the agent's composed rules using the live
    /// default permission effect (`allow` by default).
    #[must_use]
    pub fn evaluate(&self, agent: Option<&str>, action: &str, resource: &str) -> Effect {
        let snap = self.snapshot();
        let default = snap.default_permission_effect;
        if let Some(canonical) = agent.map(normalize_agent_id)
            && let Some(state) = snap.agents.iter().find(|state| state.id == canonical)
        {
            return evaluate_rules_with_default(
                state.permissions.iter(),
                action,
                resource,
                default,
            );
        }
        evaluate_rules_with_default(snap.permissions.iter(), action, resource, default)
    }
}
