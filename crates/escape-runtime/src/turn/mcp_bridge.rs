//! Runtime tool bridge for external agent harnesses (`escape-agent mcp`).
//!
//! Exposes session-scoped orchestration, box, goal, skill, key-health, and
//! (when direct tools are permitted) lane tools over HTTP/CLI while enforcing the
//! exact same Complex Mode root-tool restrictions and permission rules as
//! `escape-runtime`'s native turn loop.

use std::path::PathBuf;
use std::sync::Arc;

use escape_config::Effect as ConfigEffect;
use escape_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use escape_types::message::StructuredError;
use escape_types::{MessageId, SessionInfo};
use serde_json::{Map, Value};

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::permissions::{
    authorize_tool_call, denied_by_complex_side_effect, emit_policy_denied, policy_tool_error,
    tool_action,
};
use super::session::{
    is_complex_root_restricted_tool, is_orchestrator_allowed_job_action,
    is_orchestrator_blocked_tool, is_root_restricted_tool_for,
};
use super::tools::{
    build_shell_run_config, maybe_attach_post_edit_intelligence, record_tree_verification_for_tool,
    redact_metadata, redact_structured_error, strip_expectation_with_schema,
    tool_content_with_limit,
};
use super::types::{AuthFailure, PendingToolCall, ResolvedTurn, ToolOutcome};
use crate::capability;

struct StripSettleGuard {
    observer: Option<Arc<escape_observer::ObserverEngine>>,
    call_id: String,
    settled: bool,
}

impl StripSettleGuard {
    fn disarm(&mut self) {
        self.settled = true;
    }
}

impl Drop for StripSettleGuard {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Some(engine) = self.observer.as_deref() {
            engine.observe_settle(
                &self.call_id,
                escape_observer::StripState::Error,
                Some("dropped"),
            );
        }
    }
}

struct PreparedBridgeTool {
    turn: ResolvedTurn,
    tool: Arc<dyn Tool>,
    input_map: Map<String, Value>,
    sanitized_input: Value,
    pending: PendingToolCall,
    cancel: Arc<CancelToken>,
    root_tools_mode: escape_config::RootToolsMode,
    heavy_primary: bool,
}

/// Whether `name` is one of Escape Agent's orchestration/coordination tools
/// exposed on the runtime MCP bridge.
///
/// Direct workspace/execution tools (`read`, `glob`, `grep`, `code_intel`,
/// `edit`, `patch`, `symbol_edit`, `write`, `shell`, `job`, `lane`, `lsp`) are
/// deliberately excluded: they must go through the normal permission/PDP path
/// rather than being auto-allowed as orchestration calls.
#[must_use]
pub fn is_orchestration_mcp_tool(name: &str) -> bool {
    matches!(
        name,
        "subagent"
            | "subagent_model"
            | "talk"
            | "roster"
            | "session_write"
            | "digest"
            | "key_health"
            | "goal_set"
            | "goal_update"
            | "goal_complete"
            | "goal_status"
            | "box_list"
            | "box_read"
            | "box_write"
            | "box_edit"
            | "box_search"
            | "box_meta"
            | "box_delete"
            | "compact_context"
            | "skill"
            | "skill_write"
            | "skill_lint"
            | "automation_create"
            | "automation_list"
            | "automation_pause"
            | "automation_resume"
            | "automation_delete"
    )
}

fn is_orchestration_bridge_tool(name: &str) -> bool {
    is_orchestration_mcp_tool(name)
}

fn is_bridge_exposed_tool(
    name: &str,
    include_direct_tools: bool,
    root_tools_mode: escape_config::RootToolsMode,
    allow_readonly_job: bool,
) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    if is_orchestration_bridge_tool(&normalized) {
        return true;
    }
    if normalized == "job"
        && (root_tools_mode == escape_config::RootToolsMode::Orchestrator || allow_readonly_job)
    {
        return true;
    }
    if !include_direct_tools {
        return false;
    }
    match root_tools_mode {
        escape_config::RootToolsMode::Full => {
            matches!(normalized.as_str(), "job" | "lane" | "shell")
        }
        escape_config::RootToolsMode::Readonly => {
            matches!(normalized.as_str(), "job" | "lane" | "shell")
                && !is_complex_root_restricted_tool(&normalized)
        }
        escape_config::RootToolsMode::Orchestrator => normalized == "job",
    }
}

impl Runtime {
    async fn load_bridge_session_info(
        &self,
        session_id: &str,
    ) -> Result<SessionInfo, RuntimeError> {
        let row = self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .ok_or_else(|| RuntimeError::SessionNotFound(session_id.to_owned()))?;
        Self::parse_session(&row)
    }

    /// Lists the runtime tools exposed to an external harness session via MCP.
    ///
    /// Note on naming vs. the standalone CLI flag:
    /// - `include_direct_tools = true` is the **runtime bridge-authoritative** mode
    ///   used when the stdio MCP process runs with `--no-direct-tools`. Passing
    ///   `--no-direct-tools` disables the CLI's standalone local filesystem/shell
    ///   implementations so the runtime HTTP bridge becomes the single source of
    ///   truth for direct tools (enforcing permissions, PDP checks, and post-edit
    ///   hooks). It mirrors `build_session_tools_with_profile` filtered by
    ///   permission rules, capability-profile visibility, and the session's
    ///   root-tool mode (`readonly`/`orchestrator`).
    /// - `include_direct_tools = false` keeps only the orchestration-only bridge
    ///   surface for standalone local direct-tool fallback.
    pub async fn mcp_bridge_tool_definitions(
        &self,
        session_id: &str,
        include_direct_tools: bool,
    ) -> Result<Vec<ToolDefinition>, RuntimeError> {
        let info = self.load_bridge_session_info(session_id).await?;
        let directory = info.location.directory.clone();
        let turn = self.resolve_turn_with_tools(&info, &directory, false)?;
        let policy = self
            .resolve_session_policy_context(
                session_id,
                &info,
                &turn.agent_id,
                &turn.session_rules,
                None,
            )
            .await?;
        let profile = capability::profile_for_session(self, session_id, Some(&turn.agent_id)).await;
        let (registry, tools, _) = self.build_session_tools_with_profile(
            &info,
            &turn.agent_id,
            &turn.session_rules,
            policy.flags,
            Some(&profile),
        );
        if include_direct_tools {
            return Ok(tools
                .into_iter()
                .filter(|def| {
                    !(policy.root_restricted
                        && is_root_restricted_tool_for(&def.name, policy.flags))
                })
                .map(|def| ToolDefinition {
                    name: def.name,
                    description: def.description,
                    parameters: def.input_schema,
                })
                .collect());
        }
        let allow_readonly_job = self.effect(&turn.agent_id, &turn.session_rules, "job", "*")
            == ConfigEffect::Deny
            && super::permissions::has_resource_scoped_allow(
                self,
                &turn.agent_id,
                &turn.session_rules,
                "job",
            );
        Ok(registry
            .definitions()
            .into_iter()
            .filter(|def| {
                let action = tool_action(&def.name);
                is_bridge_exposed_tool(
                    &def.name,
                    include_direct_tools,
                    policy.root_tools_mode,
                    allow_readonly_job,
                ) && (self.effect(&turn.agent_id, &turn.session_rules, action, "*")
                    != ConfigEffect::Deny
                    || super::permissions::has_resource_scoped_allow(
                        self,
                        &turn.agent_id,
                        &turn.session_rules,
                        action,
                    ))
                    && capability::tool_visible_with_profile(&profile, &def.name)
            })
            .collect())
    }

    /// Authorizes and executes one bridged runtime tool call for `session_id`.
    ///
    /// Infrastructure failures (missing session, store errors) return
    /// `Err(RuntimeError)`; tool/policy rejections return `Ok(Err(ToolError))` so
    /// the MCP server reports them cleanly as tool errors to the model.
    pub async fn mcp_bridge_call_tool(
        &self,
        session_id: &str,
        include_direct_tools: bool,
        tool_name: &str,
        input: Value,
    ) -> Result<Result<ToolResult, ToolError>, RuntimeError> {
        let prepared = match self
            .prepare_bridge_tool_call(session_id, include_direct_tools, tool_name, input)
            .await?
        {
            Ok(p) => p,
            Err(err) => return Ok(Err(err)),
        };

        let node = self.inner.config.store.session_node(session_id).await?;
        let root_id = node
            .as_ref()
            .map_or_else(|| session_id.to_owned(), |n| n.root_id.clone());
        let depth = node.as_ref().map_or(0, |n| n.depth);
        let started_strip = if let Some(engine) = self.observer().as_deref()
            && let Some(strip) = crate::observer::flight_strip(
                &root_id,
                session_id,
                &prepared.turn.agent_id,
                depth,
                &prepared.pending,
            ) {
            engine.observe_start(strip);
            true
        } else {
            false
        };

        let tool_token = prepared.cancel.token.child_token();
        let call_id = &prepared.pending.id;
        let mut strip_guard = StripSettleGuard {
            observer: started_strip.then(|| self.observer()).flatten(),
            call_id: call_id.clone(),
            settled: false,
        };
        let _tool_cancel =
            self.register_tool_cancel(call_id, session_id, tool_name, tool_token.clone());
        let ctx = ToolContext {
            session_id: session_id.to_owned(),
            directory: PathBuf::from(&prepared.turn.directory),
            cwd: PathBuf::from(&prepared.turn.directory),
            cancel: Some(tool_token.clone()),
            whole_read: prepared.root_tools_mode != escape_config::RootToolsMode::Orchestrator
                && (prepared.turn.agent_id == "heavy" || prepared.heavy_primary),
        };
        let shell_cfg = build_shell_run_config(self, &prepared.turn);
        let key_health = self.key_health_source();
        let semantic_oracle = self.semantic_oracle();
        let res = tokio::select! {
            biased;
            () = prepared.cancel.cancelled() => {
                Err(ToolError::new("Tool execution cancelled by user."))
            }
            () = tool_token.cancelled() => Err(ToolError::new(format!(
                "Tool call {call_id:?} ({tool_name}) was cancelled."
            ))),
            result = crate::turn::scope_tool_call_id(
                call_id.clone(),
                escape_tools::shell::with_shell_config(
                    shell_cfg,
                    escape_tools::code_map::with_semantic_oracle(
                        semantic_oracle,
                        escape_tools::key_health::with_key_health_source(
                            Some(key_health),
                            prepared.tool.execute(&ctx, prepared.sanitized_input),
                        ),
                    ),
                ),
            ) => result,
        };

        let final_res = self
            .finalize_bridge_result(
                session_id,
                tool_name,
                call_id,
                &prepared.turn,
                &prepared.input_map,
                res,
                started_strip,
            )
            .await;
        strip_guard.disarm();
        Ok(final_res)
    }

    #[allow(clippy::too_many_lines)]
    async fn prepare_bridge_tool_call(
        &self,
        session_id: &str,
        include_direct_tools: bool,
        tool_name: &str,
        mut input: Value,
    ) -> Result<Result<PreparedBridgeTool, ToolError>, RuntimeError> {
        let info = self.load_bridge_session_info(session_id).await?;
        let directory = info.location.directory.clone();
        let turn = self.resolve_turn_with_tools(&info, &directory, false)?;
        let policy = self
            .resolve_session_policy_context(
                session_id,
                &info,
                &turn.agent_id,
                &turn.session_rules,
                None,
            )
            .await?;
        let allow_readonly_job = self.effect(&turn.agent_id, &turn.session_rules, "job", "*")
            == ConfigEffect::Deny
            && super::permissions::has_resource_scoped_allow(
                self,
                &turn.agent_id,
                &turn.session_rules,
                "job",
            );
        let normalized_tool = tool_name.trim().to_ascii_lowercase();
        let structurally_exposed = if include_direct_tools {
            !(policy.root_restricted && is_root_restricted_tool_for(&normalized_tool, policy.flags))
        } else {
            is_bridge_exposed_tool(
                tool_name,
                include_direct_tools,
                policy.root_tools_mode,
                allow_readonly_job,
            )
        };
        if !structurally_exposed {
            if is_complex_root_restricted_tool(&normalized_tool) && policy.root_restricted {
                let input_obj = input.as_object().cloned().unwrap_or_default();
                let denial = denied_by_complex_side_effect(
                    &normalized_tool,
                    &input_obj,
                    &directory,
                    policy.flags.complex.level,
                );
                emit_policy_denied(
                    self,
                    session_id,
                    &directory,
                    None,
                    None,
                    &normalized_tool,
                    &denial,
                )
                .await;
                return Ok(Err(policy_tool_error(&denial)));
            }
            if policy.root_tools_mode == escape_config::RootToolsMode::Orchestrator
                && is_orchestrator_blocked_tool(&normalized_tool)
            {
                let input_obj = input.as_object().cloned().unwrap_or_default();
                let denial = crate::capability::denied_by_complex_orchestrator_tool(
                    &normalized_tool,
                    &input_obj,
                    &directory,
                    policy.flags.complex.level,
                );
                emit_policy_denied(
                    self,
                    session_id,
                    &directory,
                    None,
                    None,
                    &normalized_tool,
                    &denial,
                )
                .await;
                return Ok(Err(policy_tool_error(&denial)));
            }
            return Ok(Err(ToolError::new(format!(
                "Tool `{tool_name}` is not enabled for this MCP bridge session."
            ))));
        }
        if policy.root_tools_mode == escape_config::RootToolsMode::Orchestrator
            && tool_name.trim().eq_ignore_ascii_case("job")
        {
            let action = input
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !is_orchestrator_allowed_job_action(action) {
                let input_obj = input.as_object().cloned().unwrap_or_default();
                let denial = crate::capability::denied_by_complex_orchestrator_tool(
                    tool_name,
                    &input_obj,
                    &directory,
                    policy.flags.complex.level,
                );
                emit_policy_denied(self, session_id, &directory, None, None, tool_name, &denial)
                    .await;
                return Ok(Err(policy_tool_error(&denial)));
            }
        }

        let profile = capability::profile_for_session(self, session_id, Some(&turn.agent_id)).await;
        let (registry, _, _) = self.build_session_tools_with_profile(
            &info,
            &turn.agent_id,
            &turn.session_rules,
            policy.flags,
            Some(&profile),
        );
        let Some(tool) = registry.get(tool_name).cloned() else {
            return Ok(Err(ToolError::new(format!(
                "Tool `{tool_name}` is not registered in this runtime session."
            ))));
        };

        if let Some(obj) = input.as_object_mut() {
            obj.remove("toolSummary");
        }
        let schema = tool.schema();
        let (input_map, expectation, invalid) =
            strip_expectation_with_schema(tool_name, Some(&schema), input);
        if let Some(err) = invalid {
            return Ok(Err(ToolError::new(err.message)));
        }
        let call_id = format!("mcp_{}", escape_types::MessageId::new().as_str());
        let sanitized_input = Value::Object(input_map.clone());

        let pending = PendingToolCall {
            index: 0,
            id: call_id.clone(),
            name: tool_name.to_owned(),
            input: input_map.clone(),
            expectation,
            invalid: None,
        };
        let msg_id = MessageId::new();
        let cancel = self.bridge_cancel_token(session_id);
        if let Err(rejection) = authorize_tool_call(self, &turn, &msg_id, &pending, &cancel).await {
            let crate::turn::types::AuthorizationFailure { failure, policy } = rejection;
            match failure {
                AuthFailure::Cancelled => {
                    return Ok(Err(ToolError::new("Tool call cancelled by user.")));
                }
                AuthFailure::Denied(err) => {
                    if let Some(denial) = policy {
                        emit_policy_denied(
                            self,
                            session_id,
                            &turn.directory,
                            None,
                            Some(&call_id),
                            tool_name,
                            &denial,
                        )
                        .await;
                        return Ok(Err(policy_tool_error(&denial)));
                    }
                    return Ok(Err(ToolError::new(err.message)));
                }
            }
        }

        Ok(Ok(PreparedBridgeTool {
            turn,
            tool,
            input_map,
            sanitized_input,
            pending,
            cancel,
            root_tools_mode: policy.root_tools_mode,
            heavy_primary: policy.flags.heavy.primary,
        }))
    }

    fn bridge_cancel_token(&self, session_id: &str) -> Arc<CancelToken> {
        let active = self
            .inner
            .actors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .and_then(|handle| {
                handle
                    .cancel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            });
        active.map_or_else(
            || Arc::new(self.inner.shutdown.child()),
            |parent| Arc::new(parent.child()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_bridge_result(
        &self,
        session_id: &str,
        tool_name: &str,
        call_id: &str,
        turn: &super::types::ResolvedTurn,
        input_map: &Map<String, Value>,
        res: Result<ToolResult, ToolError>,
        started_strip: bool,
    ) -> Result<ToolResult, ToolError> {
        match res {
            Ok(mut result) => {
                let (mut parts, mut tool_metadata) = tool_content_with_limit(
                    &result,
                    &turn.directory,
                    call_id,
                    turn.tool_output.max_bytes,
                );
                // Parity with native tool execution: bridged edits/writes record
                // session mutations, mission mutation ledger rows, and post-edit
                // diagnostics/radar exactly once (the ACP projection never records
                // mutations).
                maybe_attach_post_edit_intelligence(
                    self,
                    &turn.directory,
                    tool_name,
                    input_map,
                    &mut parts,
                    &mut tool_metadata,
                    session_id,
                    Some(call_id),
                )
                .await;
                let text = crate::turn::stats::tool_text(&parts);
                if !text.is_empty() || result.output.is_some() {
                    result.output = Some(text);
                }
                result.content = serde_json::to_value(&parts).ok();
                result.metadata = tool_metadata.as_ref().map(|m| Value::Object(m.clone()));
                record_tree_verification_for_tool(
                    self,
                    session_id,
                    tool_name,
                    input_map,
                    tool_metadata.as_ref(),
                )
                .await;
                if started_strip && let Some(engine) = self.observer().as_deref() {
                    let outcome = ToolOutcome::Completed {
                        index: 0,
                        input: input_map.clone(),
                        content: parts,
                        metadata: tool_metadata,
                        executed: true,
                    };
                    let (state, text) = crate::observer::strip_result(&outcome);
                    engine.observe_settle(call_id, state, text.as_deref());
                }
                Ok(result)
            }
            Err(mut error) => {
                let mut structured = StructuredError::new("ToolError", error.message.clone());
                redact_structured_error(&mut structured);
                error.message.clone_from(&structured.message);
                let mut meta_map = error.metadata.as_ref().and_then(Value::as_object).cloned();
                redact_metadata(meta_map.as_mut());
                error.metadata = meta_map.as_ref().map(|m| Value::Object(m.clone()));
                if started_strip && let Some(engine) = self.observer().as_deref() {
                    let outcome = ToolOutcome::Failed {
                        index: 0,
                        input: input_map.clone(),
                        error: structured,
                        content: None,
                        metadata: meta_map,
                        executed: true,
                    };
                    let (state, text) = crate::observer::strip_result(&outcome);
                    engine.observe_settle(call_id, state, text.as_deref());
                }
                Err(error)
            }
        }
    }
}
