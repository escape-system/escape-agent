use std::sync::Arc;

use escape_config::{Effect as ConfigEffect, PermissionRule, SessionFlags};
use escape_llm::ToolDef;
use escape_tools::ToolRegistry;
use escape_types::{ModelRef, SessionInfo};
use serde_json::Value;

use crate::expectation;
use crate::prompt;
use crate::runtime::{Runtime, RuntimeError};

use super::super::permissions::tool_action;
use super::super::types::{
    ResolvedTurn, apply_model_body_overlay, parse_agent_request_overrides, parse_tool_output_limits,
};
use super::instructions::{agent_is_primary, session_rules};

const DEFAULT_STEPS: u64 = 50;
pub(super) const HEAVY_PRIMARY_MIN_STEPS: usize = 120;

impl Runtime {
    fn resolve_agent(&self, info: &SessionInfo) -> Result<(String, Value), RuntimeError> {
        let config = &self.inner.config;
        let agent_id = info.agent.as_deref().map_or_else(
            || config.config.default_agent(),
            |id| escape_config::normalize_agent_id(id).to_owned(),
        );
        let agent = config
            .config
            .agent(&agent_id)
            .ok_or_else(|| RuntimeError::AgentNotFound(agent_id.clone()))?;
        Ok((agent_id, agent))
    }

    pub(in crate::turn) fn resolve_turn(
        &self,
        info: &SessionInfo,
        directory: &str,
    ) -> Result<ResolvedTurn, RuntimeError> {
        self.resolve_turn_with_tools(info, directory, true)
    }

    pub(in crate::turn) fn resolve_turn_with_tools(
        &self,
        info: &SessionInfo,
        directory: &str,
        build_tools: bool,
    ) -> Result<ResolvedTurn, RuntimeError> {
        let config = &self.inner.config;
        let (agent_id, agent) = self.resolve_agent(info)?;

        let mut model_ref = info
            .model
            .clone()
            .or_else(|| agent.get("model").and_then(prompt::model_ref))
            .or_else(|| {
                config
                    .config
                    .model()
                    .and_then(|model| prompt::model_ref(&Value::String(model)))
            })
            .or_else(|| {
                config
                    .catalog
                    .current()
                    .first_model()
                    .map(|model| ModelRef {
                        id: model.id.clone(),
                        provider_id: model.provider_id.clone(),
                        variant: None,
                        credential_id: None,
                    })
            })
            .ok_or_else(|| RuntimeError::ModelUnavailable("no model configured".to_owned()))?;
        model_ref.variant = model_ref
            .variant
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
            .map(str::to_owned);
        let mut resolved = match config
            .client
            .resolve_model(&config.catalog.current(), &model_ref.to_reference())
        {
            Ok(resolved) => resolved,
            Err(err) => {
                if let Some(hook) = self.harness_turn()
                    && hook.handles(&model_ref)
                    && let Some(resolved) =
                        hook.resolve_model(&config.catalog.current(), &model_ref.to_reference())
                {
                    resolved
                } else {
                    return Err(err.into());
                }
            }
        };
        let agent_request = parse_agent_request_overrides(&agent);
        apply_model_body_overlay(&mut resolved, &agent_request.body);
        let merged = config.config.merged();
        let tool_output = parse_tool_output_limits(&merged);
        let context_window = resolved.model.limit.context;
        let session_rules = session_rules(info);
        let flags = SessionFlags::resolve_map(info.metadata.as_ref(), &merged);
        let is_primary = agent_is_primary(&config.config, &agent_id);
        let heavy_mode = agent_id == "heavy" || (is_primary && flags.primary_heavy_active());
        let (registry, tools, tool_names) = if build_tools {
            self.build_session_tools(info, &agent_id, &session_rules, flags)
        } else {
            (Arc::new(ToolRegistry::new()), Vec::new(), Vec::new())
        };

        let agent_system = agent
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let raw_max_steps = agent
            .get("steps")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_STEPS)
            .max(1);
        let base_max_steps = usize::try_from(raw_max_steps).unwrap_or(usize::MAX);
        let max_steps = if heavy_mode && is_primary {
            base_max_steps.max(HEAVY_PRIMARY_MIN_STEPS)
        } else {
            base_max_steps
        };

        Ok(ResolvedTurn {
            info: info.clone(),
            directory: directory.to_owned(),
            agent_id,
            model_ref,
            model: resolved,
            agent_system,
            agent_request,
            tool_output,
            tool_names,
            registry,
            system: Vec::new(),
            tools,
            epoch_supplement: None,
            base_max_steps,
            max_steps,
            session_rules,
            context_window,
            flags,
            heavy_mode,
            tools_built: build_tools,
        })
    }

    pub(in crate::turn) fn build_session_tools(
        &self,
        info: &SessionInfo,
        agent_id: &str,
        session_rules: &[PermissionRule],
        flags: SessionFlags,
    ) -> (Arc<ToolRegistry>, Vec<ToolDef>, Vec<String>) {
        self.build_session_tools_with_profile(info, agent_id, session_rules, flags, None)
    }

    pub(in crate::turn) fn build_session_tools_with_profile(
        &self,
        info: &SessionInfo,
        agent_id: &str,
        session_rules: &[PermissionRule],
        flags: SessionFlags,
        profile: Option<&crate::capability::EffectiveCapabilityProfile>,
    ) -> (Arc<ToolRegistry>, Vec<ToolDef>, Vec<String>) {
        let mut merged = ToolRegistry::new();
        merged.extend(&self.inner.config.tools);
        for tool in self.provider_tools(info, agent_id) {
            merged.register(tool);
        }
        merged.extend(
            &crate::subagent::SubagentTools::new_with_flags(self.clone(), flags).registry(),
        );
        merged.extend(&crate::goal::GoalTools::new(self.clone()).registry());
        merged.extend(&crate::context_box::BoxTools::new(self.clone()).registry());
        merged.extend(&crate::skill::SkillTools::new(self.clone()).registry());
        merged.register(Arc::new(escape_tools::KeyHealthTool));
        merged.extend(&crate::job::JobTools::new(self.clone()).registry());
        if let Some(automations) = self.automations()
            && automations.enabled(&info.location.directory)
        {
            merged.extend(&crate::automation::AutomationTools::new(self.clone()).registry());
        }
        let registry = Arc::new(merged);
        let (tools, tool_names) =
            self.render_session_tools(&registry, agent_id, session_rules, profile);
        (registry, tools, tool_names)
    }

    pub(in crate::turn) fn render_session_tools(
        &self,
        registry: &ToolRegistry,
        agent_id: &str,
        session_rules: &[PermissionRule],
        profile: Option<&crate::capability::EffectiveCapabilityProfile>,
    ) -> (Vec<ToolDef>, Vec<String>) {
        let mut tools = Vec::new();
        let mut tool_names = Vec::new();
        for definition in registry.definitions() {
            let action = tool_action(&definition.name);
            if self.effect(agent_id, session_rules, action, "*") == ConfigEffect::Deny
                && !super::super::permissions::has_resource_scoped_allow(
                    self,
                    agent_id,
                    session_rules,
                    action,
                )
            {
                continue;
            }
            if let Some(profile) = profile
                && !crate::capability::tool_visible_with_profile(profile, &definition.name)
            {
                continue;
            }
            let mut schema = definition.parameters;
            expectation::inject(&mut schema);
            tool_names.push(definition.name.clone());
            tools.push(ToolDef::new(
                definition.name,
                definition.description,
                schema,
            ));
        }
        (tools, tool_names)
    }
}
