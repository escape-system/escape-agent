use std::collections::BTreeSet;
use std::sync::Arc;

use oc_config::{Effect as ConfigEffect, PermissionRule, SessionFlags};
use oc_llm::ToolDef;
use oc_tools::ToolRegistry;
use oc_types::{ModelRef, SessionInfo};
use serde_json::Value;

use crate::expectation;
use crate::instructions::InstructionSet;
use crate::prompt;
use crate::runtime::{ActorHandle, Runtime, RuntimeError};

use super::permissions::tool_action;
use super::types::{
    ResolvedTurn, SessionInstructionsUpdated, apply_model_body_overlay,
    parse_agent_request_overrides, parse_tool_output_limits,
};

mod credentials;
mod instructions;

pub(in crate::turn) use credentials::CredentialPoolStatus;
pub use instructions::is_complex_root_restricted_tool;
use instructions::{agent_is_primary, session_rules};
pub(crate) use instructions::{is_root_restricted_tool_for, team_role_instructions};

pub(in crate::turn) struct SessionPolicyContext {
    pub(in crate::turn) node: Option<oc_store::SessionNodeRow>,
    pub(in crate::turn) depth: u32,
    pub(in crate::turn) flags: SessionFlags,
    pub(in crate::turn) explicit_mode: Option<String>,
    pub(in crate::turn) is_primary_session: bool,
    pub(in crate::turn) root_restricted: bool,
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
}

const DEFAULT_STEPS: u64 = 50;
const HEAVY_PRIMARY_MIN_STEPS: usize = 120;

impl Runtime {
    fn resolve_agent(&self, info: &SessionInfo) -> Result<(String, Value), RuntimeError> {
        let config = &self.inner.config;
        let agent_id = info.agent.as_deref().map_or_else(
            || config.config.default_agent().to_owned(),
            |id| oc_config::normalize_agent_id(id).to_owned(),
        );
        let agent = config
            .config
            .agent(&agent_id)
            .ok_or_else(|| RuntimeError::AgentNotFound(agent_id.clone()))?;
        Ok((agent_id, agent))
    }

    pub(super) fn resolve_turn(
        &self,
        info: &SessionInfo,
        directory: &str,
    ) -> Result<ResolvedTurn, RuntimeError> {
        self.resolve_turn_with_tools(info, directory, true)
    }

    pub(super) fn resolve_turn_with_tools(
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
        let tool_output = parse_tool_output_limits(config.config.merged());
        let context_window = resolved.model.limit.context;
        let session_rules = session_rules(info);
        let flags = SessionFlags::resolve_map(info.metadata.as_ref(), config.config.merged());
        let is_primary = agent_is_primary(&config.config, &agent_id);
        let heavy_mode = agent_id == "heavy"
            || (is_primary && flags.heavy.primary && !flags.complex.restricts_root_tools());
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
        merged.register(Arc::new(oc_tools::KeyHealthTool));
        merged.extend(&crate::job::JobTools::new(self.clone()).registry());
        let registry = Arc::new(merged);

        let mut tools = Vec::new();
        let mut tool_names = Vec::new();
        for definition in registry.definitions() {
            let action = tool_action(&definition.name);
            if self.effect(agent_id, session_rules, action, "*") == ConfigEffect::Deny {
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
        (registry, tools, tool_names)
    }

    pub(super) async fn refresh_turn_instructions(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
    ) -> Result<(), RuntimeError> {
        let handle = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .get(session)
            .cloned();
        if let Some(handle) = handle {
            let latest_info = match self.inner.config.store.get_session(session).await? {
                Some(row) => Self::parse_session(&row).unwrap_or_else(|_| turn.info.clone()),
                None => turn.info.clone(),
            };
            turn.info = latest_info.clone();
            turn.session_rules = session_rules(&turn.info);
            self.refresh_instructions(session, turn, &latest_info, &handle)
                .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn refresh_instructions(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        info: &SessionInfo,
        handle: &Arc<ActorHandle>,
    ) -> Result<(), RuntimeError> {
        let node = self.inner.config.store.session_node(session).await?;
        let depth = node.as_ref().map_or(0, |node| node.depth);
        let root = node
            .as_ref()
            .map_or_else(|| session.to_owned(), |node| node.root_id.clone());
        let goal_value = self.inner.config.store.get_goal(&root).await?;
        let fresh_epoch = handle
            .instructions
            .lock()
            .expect("instruction set")
            .is_none();
        let goal = goal_value
            .as_ref()
            .map(crate::goal_store::snapshot)
            .filter(|snapshot| !fresh_epoch || !snapshot.status.is_terminal());
        let mut box_rows = self
            .inner
            .config
            .store
            .list_boxes(oc_store::BoxQuery {
                root_id: root.clone(),
                session_id: Some(session.to_owned()),
                limit: crate::context_box::BOX_INDEX_QUERY_MAX,
                ..oc_store::BoxQuery::default()
            })
            .await
            .map_or_else(
                |error| {
                    tracing::warn!(
                        session = %session,
                        error = %error,
                        "could not read context boxes for the prompt index"
                    );
                    Vec::new()
                },
                |page| page.items,
            );
        box_rows.retain(|item| {
            let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
            self.effect(&turn.agent_id, &turn.session_rules, "box:read", key) != ConfigEffect::Deny
        });

        let is_primary_root = depth == 0
            && node
                .as_ref()
                .is_none_or(|row| row.peer_id.is_none() && row.role == "primary");
        let project_box_rows = if is_primary_root {
            let mut rows = self
                .project_box_index_rows(info.project_id.as_ref())
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        session = %session,
                        error = %error.message,
                        "could not read project boxes for the prompt index"
                    );
                    Vec::new()
                });
            rows.retain(|item| {
                let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                self.effect(&turn.agent_id, &turn.session_rules, "box:read", key)
                    != ConfigEffect::Deny
            });
            Some(rows)
        } else {
            None
        };

        let live_project_keys: BTreeSet<String> = if !fresh_epoch && is_primary_root {
            let keys = self
                .inner
                .config
                .store
                .project_box_keys(info.project_id.as_ref())
                .await
                .unwrap_or_default();
            keys.into_iter()
                .filter(|key| {
                    self.effect(&turn.agent_id, &turn.session_rules, "box:read", key)
                        != ConfigEffect::Deny
                })
                .collect()
        } else {
            BTreeSet::new()
        };

        let assembly = prompt::assemble_instructions(&prompt::InstructionContext {
            config: &self.inner.config.config,
            agent_id: &turn.agent_id,
            project_id: info.project_id.as_ref(),
            session_id: session,
            root_id: &root,
            depth,
            directory: &turn.directory,
            goal: goal.as_ref(),
            boxes: Some(&box_rows),
            project_boxes: project_box_rows.as_deref(),
        })
        .await;

        let (initial, delta, has_project_boxes, supplement) = {
            let mut guard = handle.instructions.lock().expect("instruction set");
            if let Some(set) = guard.as_mut() {
                let pin_project =
                    set.project_box_pin_holds_with_live_keys(&assembly.sources, &live_project_keys);
                let supplement = set.epoch_supplement(&assembly.sources);
                let stabilized = set.stabilize_epoch_sources_with(&assembly.sources, pin_project);
                let delta = set.commit(&stabilized);
                let has_project_boxes = set.source("oc/project-boxes").is_some();
                (
                    set.initial().to_owned(),
                    Some(delta),
                    has_project_boxes,
                    supplement,
                )
            } else {
                let set = InstructionSet::new(&assembly.sources);
                let initial = set.initial().to_owned();
                let has_project_boxes = set.source("oc/project-boxes").is_some();
                *guard = Some(set);
                (initial, None, has_project_boxes, None)
            }
        };
        if let Some(delta) = delta
            && !delta.delta.is_empty()
        {
            self.emit(
                session,
                &turn.directory,
                SessionInstructionsUpdated {
                    session_id: session.to_owned(),
                    delta: delta.delta,
                    text: delta.text,
                },
            )
            .await?;
        }

        turn.epoch_supplement = supplement;
        let policy = self
            .resolve_session_policy_context(
                session,
                info,
                &turn.agent_id,
                &turn.session_rules,
                node,
            )
            .await?;
        let flags = policy.flags;
        let was_heavy = turn.heavy_mode;
        let root_restricted = policy.root_restricted;
        turn.heavy_mode = turn.agent_id == "heavy"
            || (policy.is_primary_session && flags.heavy.primary && !root_restricted);
        turn.max_steps = if policy.is_primary_session && flags.heavy.primary && !root_restricted {
            turn.base_max_steps.max(HEAVY_PRIMARY_MIN_STEPS)
        } else {
            turn.base_max_steps
        };
        if !turn.tools_built || flags != turn.flags || was_heavy != turn.heavy_mode {
            turn.flags = flags;
            let (registry, tools, tool_names) =
                self.build_session_tools(info, &turn.agent_id, &turn.session_rules, flags);
            turn.registry = registry;
            turn.tools = tools;
            turn.tool_names = tool_names;
            turn.tools_built = true;
        }
        if root_restricted {
            turn.tools
                .retain(|tool| !is_root_restricted_tool_for(&tool.name, flags));
            turn.tool_names
                .retain(|name| !is_root_restricted_tool_for(name, flags));
        }
        turn.system = prompt::system_prefix(
            turn.agent_system.as_deref(),
            &turn.tool_names,
            &turn.directory,
            has_project_boxes,
            &initial,
        );
        for mode_block in
            crate::subagent::flags::mode_instructions(crate::subagent::flags::ModePromptContext {
                flags,
                explicit_mode: policy.explicit_mode.as_deref(),
                depth: policy.depth,
                role: policy.mode_role,
                is_heavy_agent: turn.agent_id == "heavy",
                can_spawn: policy.can_spawn,
                is_harness: false,
            })
        {
            turn.system.push(mode_block);
        }
        if let Some(coord_block) = team_role_instructions(policy.node.as_ref(), info, flags) {
            turn.system.push(coord_block);
        }
        if let Some(key_health) = crate::key_health::key_health_block(self).await {
            turn.system.push(key_health);
        }
        Ok(())
    }

    pub(in crate::turn) async fn resolve_session_policy_context(
        &self,
        session: &str,
        info: &SessionInfo,
        agent_id: &str,
        session_rules: &[oc_config::PermissionRule],
        preloaded_node: Option<oc_store::SessionNodeRow>,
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
        let root_restricted = is_primary_root && flags.complex.restricts_root_tools();
        let can_spawn =
            self.effect(agent_id, session_rules, "subagent", "*") != oc_config::Effect::Deny;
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
            .unwrap_or_else(|| self.inner.config.config.default_agent().to_owned());
        self.effect(&agent_id, &session_rules(info), action, resource)
    }

    pub(super) fn effect(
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
            if oc_config::wildcard_match(action, &rule.action)
                && oc_config::wildcard_match(resource, &rule.resource)
            {
                effect = rule.effect;
            }
        }
        effect
    }
}
