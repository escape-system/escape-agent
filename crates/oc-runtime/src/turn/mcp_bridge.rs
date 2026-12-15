//! Runtime tool bridge for external agent harnesses (`escape-agent mcp`).
//!
//! Exposes session-scoped orchestration, box, goal, skill, key-health, and
//! (when direct tools are permitted) lane tools over HTTP/CLI while enforcing the
//! exact same Complex Mode root-tool restrictions and permission rules as
//! `oc-runtime`'s native turn loop.

use std::path::PathBuf;
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_tools::{ToolContext, ToolDefinition, ToolError, ToolResult};
use oc_types::{MessageId, SessionInfo};
use serde_json::Value;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::permissions::{authorize_tool_call, tool_action};
use super::session::is_complex_root_restricted_tool;
use super::tools::build_shell_run_config;
use super::types::{AuthFailure, PendingToolCall};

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

fn is_bridge_exposed_tool(name: &str, direct_allowed: bool) -> bool {
    if is_orchestration_bridge_tool(name) {
        return true;
    }
    direct_allowed && matches!(name, "job" | "lane" | "shell")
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
        let direct_allowed = include_direct_tools && !policy.root_restricted;
        let (registry, _, _) =
            self.build_session_tools(&info, &turn.agent_id, &turn.session_rules, policy.flags);
        Ok(registry
            .definitions()
            .into_iter()
            .filter(|def| {
                is_bridge_exposed_tool(&def.name, direct_allowed)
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
        mut input: Value,
    ) -> Result<Result<ToolResult, ToolError>, RuntimeError> {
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
        let direct_allowed = include_direct_tools && !policy.root_restricted;

        if !is_bridge_exposed_tool(tool_name, direct_allowed) {
            if is_complex_root_restricted_tool(tool_name) && policy.root_restricted {
                return Ok(Err(ToolError::new(format!(
                    "Tool `{tool_name}` is disabled on this root session in Complex Level {}. Delegate work via `subagent(agent=\"organizer\", ...)` instead.",
                    policy.flags.complex.level
                ))));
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
            obj.remove("expectation");
        }
        let input_map = match &input {
            Value::Object(map) => map.clone(),
            _ => serde_json::Map::new(),
        };

        let call_id = format!("mcp_{}", oc_types::MessageId::new().as_str());
        let pending = PendingToolCall {
            index: 0,
            id: call_id,
            name: tool_name.to_owned(),
            input: input_map,
            expectation: None,
            invalid: None,
        };
        let msg_id = MessageId::new();
        let cancel = Arc::new(CancelToken::new());
        if let Err(failure) = authorize_tool_call(self, &turn, &msg_id, &pending, &cancel).await {
            let reason = match failure {
                AuthFailure::Denied(err) => err.message,
                AuthFailure::Cancelled => "Tool call cancelled by user.".to_owned(),
            };
            return Ok(Err(ToolError::new(reason)));
        }

        let ctx = ToolContext {
            session_id: session_id.to_owned(),
            directory: PathBuf::from(&turn.directory),
            cwd: PathBuf::from(&turn.directory),
            cancel: None,
            whole_read: !policy.root_restricted
                && (turn.agent_id == "heavy" || policy.flags.heavy.primary),
        };
        let shell_cfg = build_shell_run_config(self, &turn);
        let key_health = self.key_health_source();
        let res = oc_tools::shell::with_shell_config(
            shell_cfg,
            oc_tools::key_health::with_key_health_source(
                Some(key_health),
                tool.execute(&ctx, input),
            ),
        )
        .await;
        Ok(res)
    }
}
