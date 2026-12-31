use std::sync::Arc;

use escape_types::{MessageId, ModelRef};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runtime::{HarnessStreamEvent, HarnessTurnHook, HarnessTurnRequest, Runtime};

use super::types::{CompactionAttempt, CompactionOutcome, RecordPolicy, compaction_failure};

impl Runtime {
    pub(super) async fn compaction_harness_attempt(
        &self,
        attempt: &CompactionAttempt<'_>,
        model_ref: &ModelRef,
        hook: Arc<dyn HarnessTurnHook>,
    ) -> CompactionOutcome {
        let request = self.build_harness_compaction_request(attempt, model_ref);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge_cancel = CancellationToken::new();
        let run_cancel = bridge_cancel.clone();
        let mut handle = tokio::spawn(async move { hook.run_turn(request, run_cancel, tx).await });

        let mut summary = String::new();
        let mut event_usage: Option<escape_llm::Usage> = None;
        let mut cancelled = false;
        loop {
            tokio::select! {
                biased;
                () = attempt.cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    bridge_cancel.cancel();
                    break;
                }
                maybe_event = rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    self.note_progress_from(attempt.session, None, "compaction");
                    apply_harness_compaction_event(event, &mut summary, &mut event_usage);
                }
            }
        }
        if cancelled {
            if tokio::time::timeout(std::time::Duration::from_secs(3), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ =
                    tokio::time::timeout(std::time::Duration::from_millis(250), &mut handle).await;
            }
            return CompactionOutcome::Cancelled;
        }
        let outcome = match handle.await {
            Ok(outcome) => outcome,
            Err(join_err) => {
                return CompactionOutcome::Failed(compaction_failure(
                    escape_llm::LlmError::Provider {
                        message: format!("external harness compaction task failed: {join_err}"),
                    },
                    None,
                    RecordPolicy::ModelAndKey,
                ));
            }
        };
        while let Ok(event) = rx.try_recv() {
            apply_harness_compaction_event(event, &mut summary, &mut event_usage);
        }
        finish_harness_compaction(outcome, summary, event_usage)
    }

    fn build_harness_compaction_request(
        &self,
        attempt: &CompactionAttempt<'_>,
        model_ref: &ModelRef,
    ) -> HarnessTurnRequest {
        let CompactionAttempt {
            session,
            turn,
            model,
            messages,
            ..
        } = *attempt;
        let prompt_text = messages
            .last()
            .and_then(|msg| {
                let text = msg
                    .content
                    .iter()
                    .filter_map(escape_llm::ContentPart::as_text)
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (!text.trim().is_empty()).then_some(text)
            })
            .unwrap_or_else(|| "Summarize the conversation above cleanly.".to_owned());
        let history = &messages[..messages.len().saturating_sub(1)];
        let transcript_summary = super::super::acp::format_transcript_summary(history);
        let existing_acp_session_id = turn
            .info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get(escape_types::ACP_SESSION_ID_METADATA_KEY))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        HarnessTurnRequest {
            session_id: session.to_owned(),
            assistant_message_id: MessageId::new().as_str().to_owned(),
            directory: turn.directory.clone(),
            agent_id: turn.agent_id.clone(),
            model: model_ref.clone(),
            resolved_model: (*model).clone(),
            prompt_text,
            attachments: Vec::new(),
            transcript_summary,
            system_append: turn.agent_system.clone(),
            acp_session_id: existing_acp_session_id,
            permissions: Arc::clone(&self.inner.config.permissions),
            permission_auto_allow: false,
            orchestration_auto_allow: false,
            flags: escape_config::SessionFlags::default(),
            restricts_root_tools: false,
            root_tools_mode: escape_config::RootToolsMode::Full,
            policy_signature: escape_types::COMPACTION_POLICY_SEGMENT.to_owned(),
        }
    }
}

fn apply_harness_compaction_event(
    event: HarnessStreamEvent,
    summary: &mut String,
    usage: &mut Option<escape_llm::Usage>,
) {
    match event {
        HarnessStreamEvent::TextDelta(delta) => summary.push_str(&delta),
        HarnessStreamEvent::TextEnd(text) if !text.is_empty() => *summary = text,
        HarnessStreamEvent::Usage {
            input,
            output,
            reasoning,
            cache_read,
            cost,
        } => {
            *usage = Some(harness_usage(input, output, reasoning, cache_read, cost));
        }
        HarnessStreamEvent::TextEnd(_)
        | HarnessStreamEvent::ReasoningDelta(_)
        | HarnessStreamEvent::ReasoningEnd
        | HarnessStreamEvent::ToolCallStart { .. }
        | HarnessStreamEvent::ToolCallUpdate { .. }
        | HarnessStreamEvent::QuestionRequested { .. }
        | HarnessStreamEvent::QuestionResolved { .. } => {}
    }
}

fn harness_usage(
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cost: f64,
) -> escape_llm::Usage {
    escape_llm::Usage {
        input_tokens: u64::try_from(input).ok(),
        output_tokens: u64::try_from(output).ok(),
        cache_read_input_tokens: u64::try_from(cache_read).ok(),
        reasoning_tokens: u64::try_from(reasoning).ok(),
        total_tokens: u64::try_from(
            input
                .saturating_add(output)
                .saturating_add(reasoning)
                .saturating_add(cache_read),
        )
        .ok(),
        cost: (cost > 0.0).then_some(cost),
        ..escape_llm::Usage::default()
    }
}

pub(super) fn finish_harness_compaction(
    outcome: crate::runtime::HarnessTurnOutcome,
    summary: String,
    event_usage: Option<escape_llm::Usage>,
) -> CompactionOutcome {
    if outcome.interrupted {
        return CompactionOutcome::Cancelled;
    }
    if let Some(error) = outcome.error {
        let classified = super::super::stream::classified_provider_error(&error.message);
        return CompactionOutcome::Failed(compaction_failure(
            classified,
            None,
            RecordPolicy::ModelAndKey,
        ));
    }
    let usage = if outcome.input_tokens > 0
        || outcome.output_tokens > 0
        || outcome.reasoning_tokens > 0
        || outcome.cache_read_tokens > 0
        || outcome.cost > 0.0
    {
        Some(harness_usage(
            outcome.input_tokens,
            outcome.output_tokens,
            outcome.reasoning_tokens,
            outcome.cache_read_tokens,
            outcome.cost,
        ))
    } else {
        event_usage
    };
    if outcome.finish == escape_types::message::FinishReason::Length {
        return CompactionOutcome::Truncated { usage };
    }
    if summary.trim().is_empty() {
        return CompactionOutcome::Empty;
    }
    CompactionOutcome::Produced { summary, usage }
}
