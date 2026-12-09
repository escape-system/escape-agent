//! Turn execution adapter for external official agent harnesses (such as
//! Antigravity `agy acp`) that own their own loop, tools, and OAuth state.

mod events;

use std::sync::Arc;
use std::time::Duration;

use oc_llm::{ContentPart, LlmMessage, Role};
use oc_store::{NewMessage, SessionPatch};
use oc_types::message::StructuredError;
use oc_types::payload::{SessionStepEnded, SessionStepStarted, SessionUsageUpdated};
use oc_types::{CacheTokens, MessageId, SessionInfo, Tokens};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::prompt;
use crate::runtime::{
    CancelToken, HarnessAttachment, HarnessTurnHook, HarnessTurnOutcome, HarnessTurnRequest,
    Runtime, RuntimeError,
};

struct ActiveHarnessGuard {
    runtime: Runtime,
    session_id: String,
}

impl Drop for ActiveHarnessGuard {
    fn drop(&mut self) {
        self.runtime
            .inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .remove(&self.session_id);
    }
}

use super::assistant::AssistantState;
use super::session::SessionPolicyContext;
use super::types::{ExecutionOutcome, ResolvedTurn};

fn build_acp_system_append(
    turn: &ResolvedTurn,
    info: &SessionInfo,
    policy: &SessionPolicyContext,
    key_health: Option<String>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(base) = turn
        .agent_system
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(base.to_owned());
    }
    for mode_block in
        crate::subagent::flags::mode_instructions(crate::subagent::flags::ModePromptContext {
            flags: policy.flags,
            explicit_mode: policy.explicit_mode.as_deref(),
            depth: policy.depth,
            role: policy.mode_role,
            is_heavy_agent: turn.agent_id == "heavy",
        })
    {
        if !mode_block.trim().is_empty() {
            parts.push(mode_block);
        }
    }
    if let Some(coord_block) =
        super::session::team_role_instructions(policy.node.as_ref(), info, policy.flags)
    {
        parts.push(coord_block);
    }
    if let Some(acp_note) = acp_harness_orchestration_instructions(turn, policy) {
        parts.push(acp_note);
    }
    if let Some(kh) = key_health
        && !kh.trim().is_empty()
    {
        parts.push(kh);
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn acp_harness_orchestration_instructions(
    turn: &ResolvedTurn,
    policy: &SessionPolicyContext,
) -> Option<String> {
    if policy.root_restricted {
        let level = policy.flags.complex.level;
        return Some(format!(
            "[Antigravity ACP Runtime Tool Policy — Complex Level {level}]\n\
             - Direct filesystem, search, read, edit, and shell tools (including native `run_command`, `command_status`, `view_file`, `client_view_file`, `list_dir`, `find_by_name`, `grep_search`, `replace_file_content`, `multi_replace_file_content`, `write_to_file`, and MCP `read`/`glob`/`grep`/`code_map`/`edit`/`patch`/`symbol_edit`/`write`/`shell`/`lane`) are POLICY-DISABLED on this root session and will be rejected.\n\
             - Escape Agent orchestration tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `compact_context`) ARE available on your `escape-agent-orchestrator` MCP server.\n\
             - Begin immediately with your orchestration tool calls (for multi-step or inspection tasks, call `subagent` with `agent: \"organizer\"` and `background: true` as your primary delegation step — do NOT call `run_command` or direct file/search tools first).\n\
             - Always pass `background: true` (or omit `background`) when spawning subagents from an Antigravity ACP session, never `background: false`; once `organizer` / workers are running, end your turn cleanly so their completion wakes this session automatically."
        ));
    }
    if policy.is_coordinator || turn.agent_id == "organizer" {
        return Some(
            "[Antigravity ACP Coordinator Tool Policy]\n\
             - Direct shell execution and file edits are disabled on `organizer`; coordinate through `escape-agent-orchestrator` MCP tools (`key_health`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `box_*`, `goal_*`).\n\
             - When spawning workers that run on `antigravity-acp/*`, always keep `background: true` and finish your turn so queued ACP turns can execute sequentially without blocking; do not block inside `roster(wait_all=true)` while waiting on serialized ACP workers."
                .to_owned(),
        );
    }
    if policy.flags.complex.enabled || policy.flags.heavy.enabled {
        return Some(
            "[Antigravity ACP Runtime Integration]\n\
             - Escape Agent orchestration tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `lane`, `compact_context`) are exposed on the `escape-agent` MCP server.\n\
             - Always spawn `subagent` calls with `background: true` (or omit `background`) when parent and child share the Antigravity ACP runtime so turns never deadlock waiting on the ACP session lock."
                .to_owned(),
        );
    }
    None
}

fn acp_policy_signature(turn: &ResolvedTurn, policy: &SessionPolicyContext) -> String {
    let role_str = policy
        .node
        .as_ref()
        .map_or("primary", |row| row.role.as_str());
    format!(
        "agent={}|role={}|complex={}:{}|heavy={}:{}|restrict={}",
        turn.agent_id,
        role_str,
        policy.flags.complex.enabled,
        policy.flags.complex.level,
        policy.flags.heavy.enabled,
        policy.flags.heavy.primary,
        policy.root_restricted
    )
}

const MAX_SUMMARY_CHARS: usize = 8_000;
const CANCEL_WAIT: Duration = Duration::from_secs(3);

impl Runtime {
    /// Delegates one full conversational turn to `hook`, projecting its
    /// streamed reasoning, text, tool calls, usage, and session binding into
    /// durable transcript rows and SSE events.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_harness_turn(
        &self,
        session: &str,
        info: &SessionInfo,
        turn: &ResolvedTurn,
        hook: Arc<dyn HarnessTurnHook>,
        cancel: &Arc<CancelToken>,
    ) -> Result<ExecutionOutcome, RuntimeError> {
        let messages = self.list_all_messages(session).await?;
        let (prompt_text, attachments, transcript_summary) = extract_harness_prompt(&messages);
        let policy = self
            .resolve_session_policy_context(session, info, &turn.agent_id, None)
            .await?;
        let include_key_health =
            policy.root_restricted || policy.is_coordinator || turn.agent_id == "organizer";
        let key_health = if include_key_health {
            crate::key_health::key_health_block(self).await
        } else {
            None
        };
        let system_append = build_acp_system_append(turn, info, &policy, key_health);
        let policy_signature = acp_policy_signature(turn, &policy);

        let created = oc_types::now_millis();
        let mut state = AssistantState::new(
            MessageId::new(),
            turn.agent_id.clone(),
            turn.model_ref.clone(),
            created,
        );
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: state.id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "assistant".to_owned(),
                data: state.data(),
                time_created: created,
            })
            .await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepStarted {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                agent: turn.agent_id.clone(),
                model: turn.model_ref.clone(),
                snapshot: None,
                started: created,
            },
        )
        .await?;

        let existing_acp_session_id = info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("acpSessionID"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let permission_auto_allow = self.effect(&turn.agent_id, &turn.session_rules, "edit", "*")
            == oc_config::Effect::Allow
            && self.effect(&turn.agent_id, &turn.session_rules, "bash", "*")
                == oc_config::Effect::Allow;
        let orchestration_auto_allow =
            self.effect(&turn.agent_id, &turn.session_rules, "subagent", "*")
                != oc_config::Effect::Ask
                && self.effect(&turn.agent_id, &turn.session_rules, "read", "*")
                    == oc_config::Effect::Allow;

        let request = HarnessTurnRequest {
            session_id: session.to_owned(),
            assistant_message_id: state.id.as_str().to_owned(),
            directory: turn.directory.clone(),
            agent_id: turn.agent_id.clone(),
            model: turn.model_ref.clone(),
            resolved_model: turn.model.clone(),
            prompt_text,
            attachments,
            transcript_summary,
            system_append,
            acp_session_id: existing_acp_session_id.clone(),
            permissions: Arc::clone(&self.inner.config.permissions),
            permission_auto_allow,
            orchestration_auto_allow,
            flags: policy.flags,
            restricts_root_tools: policy.root_restricted,
            policy_signature,
        };

        self.inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .insert(session.to_owned());
        let _active_harness_guard = ActiveHarnessGuard {
            runtime: self.clone(),
            session_id: session.to_owned(),
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge_cancel = CancellationToken::new();
        let run_cancel = bridge_cancel.clone();
        let mut handle = tokio::spawn(async move { hook.run_turn(request, run_cancel, tx).await });

        let mut usage_recorded = false;
        let mut cancelled_by_runtime = false;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled(), if !cancelled_by_runtime => {
                    cancelled_by_runtime = true;
                    bridge_cancel.cancel();
                    break;
                }
                maybe_event = rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    self.apply_harness_event(
                        session,
                        turn,
                        &mut state,
                        event,
                        &mut usage_recorded,
                    ).await?;
                }
            }
        }

        if cancelled_by_runtime {
            while let Ok(event) = rx.try_recv() {
                let _ = self
                    .apply_harness_event(session, turn, &mut state, event, &mut usage_recorded)
                    .await;
            }
            let _ = tokio::time::timeout(CANCEL_WAIT, &mut handle).await;
            self.close_reasoning(session, turn, &mut state).await?;
            self.close_text(session, turn, &mut state).await?;
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            return Ok(ExecutionOutcome::Interrupted(cancel.reason()));
        }

        let outcome: HarnessTurnOutcome = match handle.await {
            Ok(out) => out,
            Err(err) => {
                let structured = StructuredError::new(
                    "InternalError",
                    format!("external harness task failed: {err}"),
                );
                self.fail_step(session, turn, state, structured.clone(), None, 0.0)
                    .await?;
                return Ok(ExecutionOutcome::Failed(structured));
            }
        };

        while let Ok(event) = rx.try_recv() {
            self.apply_harness_event(session, turn, &mut state, event, &mut usage_recorded)
                .await?;
        }

        self.close_reasoning(session, turn, &mut state).await?;
        self.close_text(session, turn, &mut state).await?;

        if let Some(new_acp_id) = outcome.acp_session_id.as_deref()
            && existing_acp_session_id.as_deref() != Some(new_acp_id)
        {
            let mut meta = info.metadata.clone().unwrap_or_default();
            meta.insert(
                "acpSessionID".to_owned(),
                Value::String(new_acp_id.to_owned()),
            );
            let _ = self
                .inner
                .config
                .store
                .patch_session(
                    session,
                    SessionPatch {
                        metadata: Some(Value::Object(meta)),
                        ..SessionPatch::default()
                    },
                )
                .await;
        }

        if outcome.interrupted {
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            let reason = if cancel.is_cancelled() {
                cancel.reason()
            } else {
                oc_types::InterruptReason::User
            };
            return Ok(ExecutionOutcome::Interrupted(reason));
        }

        let tokens = Tokens {
            input: outcome.input_tokens,
            output: outcome.output_tokens,
            reasoning: outcome.reasoning_tokens,
            cache: CacheTokens {
                read: outcome.cache_read_tokens,
                write: 0,
            },
        };
        if let Some(error) = outcome.error {
            self.fail_step(
                session,
                turn,
                state,
                error.clone(),
                (!usage_recorded).then_some(tokens),
                outcome.cost,
            )
            .await?;
            return Ok(ExecutionOutcome::Failed(error));
        }

        state.completed = Some(oc_types::now_millis());
        state.finish = Some(outcome.finish);
        state.raw_finish = outcome.raw_finish;
        if !usage_recorded
            && (tokens.input > 0
                || tokens.output > 0
                || tokens.reasoning > 0
                || tokens.cache.read > 0
                || outcome.cost > 0.0)
        {
            state.tokens = Some(tokens.clone());
            state.cost = Some(outcome.cost);
            self.inner
                .config
                .store
                .add_session_usage(
                    session,
                    outcome.cost,
                    tokens.input,
                    tokens.output,
                    tokens.reasoning,
                    tokens.cache.read,
                    tokens.cache.write,
                )
                .await?;
            self.emit(
                session,
                &turn.directory,
                SessionUsageUpdated {
                    session_id: Runtime::session_id(session),
                    cost: outcome.cost,
                    tokens: tokens.clone(),
                },
            )
            .await?;
        }
        let final_tokens = state.tokens.clone().unwrap_or(tokens);
        let final_cost = state.cost.unwrap_or(outcome.cost);
        self.persist_assistant(session, &state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                finish: outcome.finish,
                raw_finish: state.raw_finish.clone(),
                native: None,
                cost: final_cost,
                tokens: final_tokens,
                snapshot: None,
                files: None,
            },
        )
        .await?;

        Ok(ExecutionOutcome::Succeeded)
    }
}

fn extract_harness_prompt(rows: &[Value]) -> (String, Vec<HarnessAttachment>, Option<String>) {
    let llm_messages = prompt::messages_from_store(rows);
    let Some(last_user_idx) = llm_messages.iter().rposition(|m| m.role == Role::User) else {
        return ("Continue".to_owned(), Vec::new(), None);
    };
    let (prompt_text, attachments) = extract_user_message(&llm_messages[last_user_idx]);
    let summary = if last_user_idx > 0 {
        format_transcript_summary(&llm_messages[..last_user_idx])
    } else {
        None
    };
    (prompt_text, attachments, summary)
}

fn extract_user_message(message: &LlmMessage) -> (String, Vec<HarnessAttachment>) {
    let mut text_parts = Vec::new();
    let mut attachments = Vec::new();
    for part in &message.content {
        match part {
            ContentPart::Text { text } => {
                if !text.trim().is_empty() {
                    text_parts.push(text.clone());
                }
            }
            ContentPart::Image { media_type, data } => attachments.push(HarnessAttachment {
                data: data.clone(),
                mime_type: media_type.clone(),
                filename: None,
            }),
            ContentPart::Document {
                media_type,
                data,
                filename,
            } => attachments.push(HarnessAttachment {
                data: data.clone(),
                mime_type: media_type.clone(),
                filename: filename.clone(),
            }),
            ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
        }
    }
    let prompt_text = if text_parts.is_empty() {
        "Continue".to_owned()
    } else {
        text_parts.join("\n\n")
    };
    (prompt_text, attachments)
}

pub(super) fn format_transcript_summary(history: &[LlmMessage]) -> Option<String> {
    let mut lines = Vec::new();
    for msg in history {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
            Role::Tool => continue,
        };
        let mut text = String::new();
        for part in &msg.content {
            if let ContentPart::Text { text: chunk } = part {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(chunk.trim());
            }
        }
        if !text.is_empty() {
            lines.push(format!("[{role}]: {text}"));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join("\n");
    if joined.chars().count() <= MAX_SUMMARY_CHARS {
        return Some(joined);
    }
    let keep = MAX_SUMMARY_CHARS.saturating_sub(4);
    let tail: String = joined
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(format!("...\n{tail}"))
}
