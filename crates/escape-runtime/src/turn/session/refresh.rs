use std::collections::BTreeSet;
use std::sync::Arc;

use escape_config::Effect as ConfigEffect;
use escape_types::SessionInfo;
use serde_json::Value;

use crate::instructions::InstructionSet;
use crate::prompt;
use crate::runtime::{ActorHandle, Runtime, RuntimeError};

use super::super::types::{ResolvedTurn, SessionInstructionsUpdated, apply_model_body_overlay};
use super::instructions::{is_root_restricted_tool_for, session_rules, team_role_instructions};
use super::resolve::HEAVY_PRIMARY_MIN_STEPS;

impl Runtime {
    pub(in crate::turn) async fn refresh_turn_instructions(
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
            // Live mid-turn model reload: if `subagent_model`, the UI picker,
            // or observer `switch_model` patched `session_v2.model` while this
            // session was running, adopt the new model on the very next step.
            if let Some(mut next_model) = latest_info.model.clone() {
                next_model.variant = next_model
                    .variant
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
                    .map(str::to_owned);
                if next_model != turn.model_ref {
                    let catalog = self.inner.config.catalog.current();
                    let resolved = match self
                        .inner
                        .config
                        .client
                        .resolve_model(&catalog, &next_model.to_reference())
                    {
                        Ok(resolved) => Some(resolved),
                        Err(err) => {
                            if let Some(hook) = self.harness_turn()
                                && hook.handles(&next_model)
                            {
                                hook.resolve_model(&catalog, &next_model.to_reference())
                            } else {
                                tracing::warn!(
                                    session = %session,
                                    model = %next_model.to_reference(),
                                    error = %err,
                                    "could not hot-reload patched session model mid-turn; keeping active model"
                                );
                                None
                            }
                        }
                    };
                    if let Some(mut resolved) = resolved {
                        apply_model_body_overlay(&mut resolved, &turn.agent_request.body);
                        turn.context_window = resolved.model.limit.context;
                        turn.model_ref = next_model;
                        turn.model = resolved;
                    }
                }
            }
            self.refresh_instructions(session, turn, &latest_info, &handle)
                .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(in crate::turn) async fn refresh_instructions(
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
            .list_boxes(escape_store::BoxQuery {
                root_id: root.clone(),
                session_id: Some(session.to_owned()),
                limit: crate::context_box::BOX_INDEX_QUERY_MAX,
                ..escape_store::BoxQuery::default()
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
        let primary_heavy = policy.primary_heavy_active();
        turn.heavy_mode = turn.agent_id == "heavy" || primary_heavy;
        turn.max_steps = if primary_heavy {
            turn.base_max_steps.max(HEAVY_PRIMARY_MIN_STEPS)
        } else {
            turn.base_max_steps
        };
        let profile =
            crate::capability::profile_for_session(self, session, Some(&turn.agent_id)).await;
        if !turn.tools_built || flags != turn.flags || was_heavy != turn.heavy_mode {
            turn.flags = flags;
            let (registry, tools, tool_names) = self.build_session_tools_with_profile(
                info,
                &turn.agent_id,
                &turn.session_rules,
                flags,
                Some(&profile),
            );
            turn.registry = registry;
            turn.tools = tools;
            turn.tool_names = tool_names;
            turn.tools_built = true;
        } else {
            let (tools, tool_names) = self.render_session_tools(
                &turn.registry,
                &turn.agent_id,
                &turn.session_rules,
                Some(&profile),
            );
            turn.tools = tools;
            turn.tool_names = tool_names;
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
        let session_identity_block =
            build_session_identity_block(self, session, &root, turn, info, policy.node.as_ref())
                .await;
        if let Some(last) = turn.system.last_mut() {
            last.push_str("\n\n");
            last.push_str(&session_identity_block);
        } else {
            turn.system.push(session_identity_block);
        }
        let is_harness = self
            .harness_turn()
            .is_some_and(|hook| hook.handles(&turn.model_ref));
        for mode_block in
            crate::subagent::flags::mode_instructions(crate::subagent::flags::ModePromptContext {
                flags,
                explicit_mode: policy.explicit_mode.as_deref(),
                depth: policy.depth,
                role: policy.mode_role,
                is_heavy_agent: turn.agent_id == "heavy",
                can_spawn: policy.can_spawn,
                is_harness,
            })
        {
            turn.system.push(mode_block);
        }
        if let Some(block) = crate::capability::acp::profile_prompt_block(&profile) {
            turn.system.push(block);
        }
        if let Some(coord_block) = team_role_instructions(policy.node.as_ref(), info, flags) {
            turn.system.push(coord_block);
        }
        match policy.root_tools_mode {
            escape_config::RootToolsMode::Full => {}
            escape_config::RootToolsMode::Readonly => {
                turn.system.push(format!(
                    "[Primary Capability Preservation — Readonly Root (Complex Level {}/4)]\n\
                     - Core direct capabilities remain available on this root session: `read`, `glob`, `grep`, `code_intel`/`code_map`, `shell` (for reads, builds, tests, git; governed by normal permissions/sandbox), `job`/`lane`, plus orchestration, goals, boxes, skills, plan and verify tools.\n\
                     - Direct mutation tools (`write`, `edit`, `patch`, `symbol_edit`) are restricted (`reason_code=complex_side_effect_denied` / alternative `delegate` to a class `subagent(agent=\"organizer\", ...)`).",
                    flags.complex.level
                ));
            }
            escape_config::RootToolsMode::Orchestrator => {
                turn.system.push(format!(
                    "[Pure Orchestrator Root — rootTools=orchestrator (Complex Level {}/4)]\n\
                     - Direct file, search, code_intel, shell, lane, and mutation tools (`read`, `glob`, `grep`, `code_intel`, `shell`, `write`, `edit`, `patch`, `symbol_edit`) are disabled on this root session (`complex_side_effect_denied` for mutations; `complex_orchestrator_tool_denied` for read/search/shell/job mutations).\n\
                     - Orchestration tools remain available: `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `box_*`, `goal_*`, `skill*`, `compact_context`, and read-only `job` (`status`/`list`/`wait`). Open separate `organizer` instances per class/phase and pass state through shared `tree` context boxes.",
                    flags.complex.level
                ));
            }
        }
        if let Some(key_health) = crate::key_health::key_health_block(self).await {
            turn.system.push(key_health);
        }
        Ok(())
    }
}

async fn build_session_identity_block(
    runtime: &Runtime,
    session: &str,
    root: &str,
    turn: &ResolvedTurn,
    info: &SessionInfo,
    node: Option<&escape_store::SessionNodeRow>,
) -> String {
    use std::fmt::Write as _;

    let role = node.map_or("primary", |n| n.role.as_str());
    let model_ref = turn.model_ref.to_reference();
    let mut out = format!(
        "[Session Identity]\n\
         - session_id: `{session}` | agent: `{}` | role: `{role}` | active_model: `{model_ref}`",
        turn.agent_id
    );
    if let Some(cred) = turn.model_ref.credential_id.as_deref() {
        let _ = write!(out, " (credential: `{cred}`)");
    }
    if let Some(coord) = info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("coordinatorID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = write!(out, "\n- coordinator_id: `{coord}`");
    }
    if let Some(group) = info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("group"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = write!(out, "\n- group: `{group}`");
    }
    let allow_peers = crate::subagent::allow_peers::allow_peers_from_metadata(
        info.metadata
            .as_ref()
            .map(|m| Value::Object(m.clone()))
            .as_ref(),
    );
    if !allow_peers.is_empty() {
        let _ = write!(out, "\n- allow_peers: `{}`", allow_peers.join(", "));
    }
    if role == "primary" || role == "coordinator" {
        let overrides =
            crate::subagent::model_control::load_tree_model_overrides(runtime, root).await;
        if !overrides.is_empty() {
            let _ = write!(out, "\n- subagent_model_overrides: {}", overrides.to_json());
        }
    }
    out
}
