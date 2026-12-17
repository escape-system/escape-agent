//! Runtime tool bridge for external agent harnesses (`escape-agent mcp`).
//!
//! Exposes session-scoped orchestration, box, goal, skill, key-health, and
//! (when direct tools are permitted) lane tools over HTTP/CLI while enforcing the
//! exact same Complex Mode root-tool restrictions and permission rules as
//! `oc-runtime`'s native turn loop.

use std::path::PathBuf;
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use oc_types::message::StructuredError;
use oc_types::{MessageId, SessionInfo};
use serde_json::{Map, Value};

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::permissions::{
    authorize_tool_call, denied_by_complex_side_effect, emit_policy_denied, policy_tool_error,
    shell_guard_denial, tool_action,
};
use super::session::is_complex_root_restricted_tool;
use super::tools::{
    build_shell_run_config, record_tree_verification_for_tool, redact_metadata,
    redact_structured_error, strip_expectation, tool_content_with_limit,
};
use super::types::{AuthFailure, PendingToolCall, ResolvedTurn, ToolOutcome};

struct PreparedBridgeTool {
    turn: ResolvedTurn,
    tool: Arc<dyn Tool>,
    input_map: Map<String, Value>,
    sanitized_input: Value,
    pending: PendingToolCall,
    cancel: Arc<CancelToken>,
    root_restricted: bool,
    heavy_primary: bool,
}

fn is_orchestration_bridge_tool(name: &str) -> bool {
    matches!(
        name,
        "subagent"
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
    )
}

fn is_bridge_exposed_tool(name: &str, include_direct_tools: bool, root_restricted: bool) -> bool {
    if is_orchestration_bridge_tool(name) {
        return true;
    }
    include_direct_tools
        && matches!(name, "job" | "lane" | "shell")
        && !(root_restricted && is_complex_root_restricted_tool(name))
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
    /// Built-in local file/search tools (`read`, `edit`, `write`, `glob`,
    /// `grep`, `code_map`, `patch`, `symbol_edit`) live in the standalone MCP
    /// process when direct tools are allowed; this bridge exposes orchestration,
    /// context-box, goal, skill, credential-health, and (when direct tools are
    /// allowed) build-lane tools backed by this live `Runtime`.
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
        let (registry, _, _) =
            self.build_session_tools(&info, &turn.agent_id, &turn.session_rules, policy.flags);
        Ok(registry
            .definitions()
            .into_iter()
            .filter(|def| {
                is_bridge_exposed_tool(&def.name, include_direct_tools, policy.root_restricted)
                    && self.effect(
                        &turn.agent_id,
                        &turn.session_rules,
                        tool_action(&def.name),
                        "*",
                    ) != ConfigEffect::Deny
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
        let _tool_cancel =
            self.register_tool_cancel(call_id, session_id, tool_name, tool_token.clone());
        let ctx = ToolContext {
            session_id: session_id.to_owned(),
            directory: PathBuf::from(&prepared.turn.directory),
            cwd: PathBuf::from(&prepared.turn.directory),
            cancel: Some(tool_token.clone()),
            whole_read: !prepared.root_restricted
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
            result = oc_tools::shell::with_shell_config(
                shell_cfg,
                oc_tools::code_map::with_semantic_oracle(
                    semantic_oracle,
                    oc_tools::key_health::with_key_health_source(
                        Some(key_health),
                        prepared.tool.execute(&ctx, prepared.sanitized_input),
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
        if !is_bridge_exposed_tool(tool_name, include_direct_tools, policy.root_restricted) {
            if is_complex_root_restricted_tool(tool_name) && policy.root_restricted {
                let input_obj = input.as_object().cloned().unwrap_or_default();
                let denial = denied_by_complex_side_effect(
                    tool_name,
                    &input_obj,
                    &directory,
                    policy.flags.complex.level,
                );
                emit_policy_denied(self, session_id, &directory, None, None, tool_name, &denial)
                    .await;
                return Ok(Err(policy_tool_error(&denial)));
            }
            return Ok(Err(ToolError::new(format!(
                "Tool `{tool_name}` is not enabled for this MCP bridge session."
            ))));
        }

        let (registry, _, _) =
            self.build_session_tools(&info, &turn.agent_id, &turn.session_rules, policy.flags);
        let Some(tool) = registry.get(tool_name).cloned() else {
            return Ok(Err(ToolError::new(format!(
                "Tool `{tool_name}` is not registered in this runtime session."
            ))));
        };

        if let Some(obj) = input.as_object_mut() {
            obj.remove("toolSummary");
        }
        let (input_map, expectation, invalid) = strip_expectation(tool_name, input);
        if let Some(err) = invalid {
            return Ok(Err(ToolError::new(err.message)));
        }
        let call_id = format!("mcp_{}", oc_types::MessageId::new().as_str());
        if let Err(denial) =
            oc_tools::sandbox::pre_tool_use_secret_guard_denial(tool_name, &input_map)
        {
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
        if let Some(denial) = shell_guard_denial(tool_name, &input_map) {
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

        Ok(Ok(PreparedBridgeTool {
            turn,
            tool,
            input_map,
            sanitized_input,
            pending,
            cancel,
            root_restricted: policy.root_restricted,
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
                let (parts, tool_metadata) = tool_content_with_limit(
                    &result,
                    &turn.directory,
                    call_id,
                    turn.tool_output.max_bytes,
                );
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
