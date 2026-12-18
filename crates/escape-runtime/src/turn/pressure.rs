use escape_llm::LlmMessage;
use serde_json::Value;

use crate::prompt;
use crate::runtime::{Runtime, RuntimeError};
use crate::tokens;

use super::types;
use super::types::ResolvedTurn;

/// Token pressure for one session, used by compaction and observer advice.
///
/// `estimated` is the same anchor-aware estimate the turn loop uses,
/// `ceiling` is [`tokens::ceiling`] and `trigger` is [`tokens::trigger`], so
/// observers and the threshold path cannot disagree on the numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextPressure {
    pub(crate) estimated: u64,
    pub(crate) ceiling: u64,
    pub(crate) trigger: u64,
}

impl Runtime {
    /// Token pressure for one session, used by compaction and observer advice.
    ///
    /// Cheap and non-failing for the caller: any session/model resolve error
    /// becomes `Ok(None)` so an observer tick never fails on a stale session.
    pub(crate) async fn context_pressure(
        &self,
        session: &str,
    ) -> Result<Option<ContextPressure>, RuntimeError> {
        let Ok(Some(value)) = self.inner.config.store.get_session(session).await else {
            return Ok(None);
        };
        let Ok(info) = Runtime::parse_session(&value) else {
            return Ok(None);
        };
        let directory = info.location.directory.clone();
        let Ok(mut turn) = self.resolve_turn_with_tools(&info, &directory, true) else {
            return Ok(None);
        };
        if let Ok(policy) = self
            .resolve_session_policy_context(
                session,
                &info,
                &turn.agent_id,
                &turn.session_rules,
                None,
            )
            .await
        {
            let was_heavy = turn.heavy_mode;
            let root_restricted = policy.root_restricted;
            turn.heavy_mode = turn.agent_id == "heavy"
                || (policy.is_primary_session && policy.flags.heavy.primary && !root_restricted);
            let profile =
                crate::capability::profile_for_session(self, session, Some(&turn.agent_id)).await;
            if !turn.tools_built || policy.flags != turn.flags || was_heavy != turn.heavy_mode {
                turn.flags = policy.flags;
                let (registry, tools, tool_names) = self.build_session_tools_with_profile(
                    &info,
                    &turn.agent_id,
                    &turn.session_rules,
                    policy.flags,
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
                turn.tools.retain(|tool| {
                    !super::session::is_root_restricted_tool_for(&tool.name, policy.flags)
                });
                turn.tool_names.retain(|name| {
                    !super::session::is_root_restricted_tool_for(name, policy.flags)
                });
            }
        }
        let (has_project_boxes, instruction_initial) = if let Some(handle) = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .get(session)
            .cloned()
        {
            let guard = handle.instructions.lock().expect("instruction set");
            if let Some(set) = guard.as_ref() {
                (
                    set.source("oc/project-boxes").is_some(),
                    set.initial().to_owned(),
                )
            } else {
                (false, String::new())
            }
        } else {
            (false, String::new())
        };
        turn.system = prompt::system_prefix(
            turn.agent_system.as_deref(),
            &turn.tool_names,
            &turn.directory,
            has_project_boxes,
            &instruction_initial,
        );
        if turn.context_window == 0 {
            return Ok(None);
        }
        let context = self.load_context(session).await?;
        let estimate = self.estimate_turn_tokens(session, &turn, &context).await?;
        let compaction = self.compaction_config();
        let ceiling = tokens::ceiling(turn.context_window, compaction.ceiling_tokens);
        Ok(Some(ContextPressure {
            estimated: estimate,
            ceiling,
            trigger: tokens::trigger(ceiling, turn.context_window, compaction.buffer),
        }))
    }

    pub(super) async fn estimate_turn_tokens(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        context: &[LlmMessage],
    ) -> Result<u64, RuntimeError> {
        let heuristic = escape_llm::estimate_request_tokens(&turn.system, context, &turn.tools);
        let stored = self.list_all_messages(session).await?;
        let boundary = stored.iter().rposition(|message| {
            message.get("type").and_then(Value::as_str) == Some("compaction")
                && message.get("status").and_then(Value::as_str) == Some("completed")
        });
        let epoch_start = boundary.map_or(0, |index| index + 1);
        let active = &stored[epoch_start..];
        let anchor = active
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| {
                if message.get("type").and_then(Value::as_str) != Some("assistant") {
                    return None;
                }
                let provider = message
                    .get("model")
                    .and_then(|model| model.get("providerID"))
                    .and_then(Value::as_str)?;
                if provider != turn.model_ref.provider_id {
                    return None;
                }
                let tokens_obj = message.get("tokens")?;
                let prompt_tokens = types::prompt_tokens_from_store(tokens_obj)?;
                let output = tokens_obj
                    .get("output")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let reasoning = tokens_obj
                    .get("reasoning")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Some((
                    index,
                    types::anchor_measured(prompt_tokens, output, reasoning),
                ))
            });
        let Some((anchor_index, measured)) = anchor else {
            return Ok(heuristic);
        };
        let anchor_converted =
            prompt::messages_from_store(std::slice::from_ref(&active[anchor_index]));
        let tool_results_tokens: u64 = anchor_converted
            .iter()
            .filter(|msg| msg.role != escape_llm::Role::Assistant)
            .map(escape_llm::estimate_message_tokens)
            .sum();
        let after_converted = prompt::messages_from_store(&active[anchor_index + 1..]);
        let after_tokens = tool_results_tokens
            .saturating_add(escape_llm::estimate_messages_tokens(&after_converted));
        let anchored =
            escape_llm::estimate_prompt_tokens(Some(measured), &[]).saturating_add(after_tokens);
        Ok(heuristic.max(anchored))
    }
}
