use std::sync::Arc;
use std::time::Duration;

use super::super::super::error::{AcpError, Result};
use super::super::super::outcome::{
    PromptOutcomeBaseline, SessionDisposition, TurnFailureKind, TurnOutcomeClassification,
};
use super::super::super::protocol::{ContentBlock, PromptResponse};
use super::super::super::session::AcpClient;
use super::super::AntigravityAcpManager;
use super::super::attachments::prepare_prompt_blocks;
use super::super::types::{AcpManagerEvent, AcpPromptOutcome, PromptAttachment};

const MAX_STALE_PROMPT_RECOVERIES: usize = 3;
const STALE_PROMPT_BASE_SETTLE_MS: u64 = 250;
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

impl AntigravityAcpManager {
    /// Sends a turn to `session_id` (auto-recovering if the session was previously broken).
    pub async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome> {
        let _prompt_guard = if self.config.serialize_prompts {
            Some(self.prompt_lock.lock().await)
        } else {
            None
        };

        let (effective_id, recovered_from_broken) =
            self.prepare_session_for_turn(session_id).await?;
        self.shared
            .read_repair
            .lock()
            .await
            .reset_session(&effective_id);
        self.shared
            .plan_normalizer
            .lock()
            .await
            .reset_session(&effective_id);
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let turn_profile_id = self.active_profile_id();
        let blocks = prepare_prompt_blocks(client.capabilities(), text, attachments)?;
        let baseline =
            PromptOutcomeBaseline::capture_async(self.profile().gemini_home, effective_id.clone())
                .await;
        let active_count = self.shared.enter_active_turn(&effective_id);
        let active_turn_guard = ActiveTurnGuard {
            shared: &self.shared,
            session_id: effective_id.clone(),
            clear_pending_on_drop: true,
        };
        if active_count == 1 {
            self.shared.clear_pending_for_session(&effective_id).await;
        }
        let prompt_result = self
            .run_prompt_with_stale_recovery(&client, &effective_id, blocks)
            .await;
        // Drain all buffered session/update notifications (including spawn_blocking
        // diff normalization) before emitting TurnCompleted/TurnFailed or returning.
        self.flush_update_pump().await;
        // Release active-turn tracking before failure rotation so `!serialize_prompts`
        // can accurately detect whether sibling concurrent prompts are still running.
        drop(active_turn_guard);
        let resp: PromptResponse = match prompt_result {
            Ok(resp) => resp,
            Err(err) => {
                return self
                    .handle_prompt_error(
                        &effective_id,
                        &turn_profile_id,
                        recovered_from_broken,
                        err,
                    )
                    .await;
            }
        };

        let failure = baseline.classify_async(&resp.stop_reason, None).await;
        let mut rotated_to_profile = None;
        if let Some(ref fail) = failure {
            if fail.disposition == SessionDisposition::Broken
                && let Some(entry) = self.shared.sessions.write().await.get_mut(&effective_id)
            {
                entry.broken = true;
            }
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.clone(),
                failure: fail.clone(),
            });
            rotated_to_profile = self
                .handle_turn_failure_rotation(&turn_profile_id, fail.kind, fail.reset_at.as_deref())
                .await;
        } else {
            self.shared.emit(AcpManagerEvent::TurnCompleted {
                session_id: effective_id.clone(),
                stop_reason: resp.stop_reason.clone(),
            });
        }
        Ok(AcpPromptOutcome {
            session_id: effective_id,
            stop_reason: resp.stop_reason,
            recovered_from_broken,
            failure,
            rotated_to_profile,
        })
    }

    async fn prepare_session_for_turn(&self, session_id: &str) -> Result<(String, bool)> {
        let entry = self
            .shared
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown ACP session '{session_id}'"))
            })?;
        let _ = self.ensure_connected(&entry.cwd).await?;
        let still_live = self.shared.sessions.read().await.contains_key(session_id);
        if !entry.broken && still_live {
            return Ok((session_id.to_owned(), false));
        }
        if !entry.broken
            && let Some(reattached) = self
                .try_reattach_session(
                    &entry.cwd,
                    session_id,
                    &entry.mode_id,
                    entry.system_prompt_append.as_deref(),
                    &entry.policy,
                )
                .await
        {
            return Ok((reattached.session_id, false));
        }
        let fresh = self
            .new_session_with_policy(
                &entry.cwd,
                Some(&entry.mode_id),
                entry.system_prompt_append.as_deref(),
                entry.policy,
            )
            .await?;
        for opt in &entry.config_options {
            if let (Some(id), Some(val)) = (
                opt.get("id").and_then(serde_json::Value::as_str),
                opt.get("currentValue").and_then(serde_json::Value::as_str),
            ) {
                let fresh_current = fresh.config_options.iter().find_map(|o| {
                    (o.get("id").and_then(serde_json::Value::as_str) == Some(id))
                        .then(|| o.get("currentValue").and_then(serde_json::Value::as_str))
                        .flatten()
                });
                if fresh_current != Some(val) {
                    let _ = self.set_session_config(&fresh.session_id, id, val).await;
                }
            }
        }
        let _ = self.close_session(session_id).await;
        Ok((fresh.session_id, true))
    }

    async fn handle_prompt_error(
        &self,
        effective_id: &str,
        turn_profile_id: &str,
        recovered_from_broken: bool,
        err: AcpError,
    ) -> Result<AcpPromptOutcome> {
        self.shared.clear_pending_for_session(effective_id).await;
        if is_stale_running_prompt_error(&err) {
            if let Some(entry) = self.shared.sessions.write().await.get_mut(effective_id) {
                entry.broken = true;
            }
            let fail = stale_prompt_failure(&err);
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.to_owned(),
                failure: fail.clone(),
            });
            return Ok(AcpPromptOutcome {
                session_id: effective_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken,
                failure: Some(fail),
                rotated_to_profile: None,
            });
        }
        if let Some(fail) = classify_prompt_rpc_error(&err) {
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.to_owned(),
                failure: fail.clone(),
            });
            let rotated_to_profile = self
                .handle_turn_failure_rotation(turn_profile_id, fail.kind, fail.reset_at.as_deref())
                .await;
            return Ok(AcpPromptOutcome {
                session_id: effective_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken,
                failure: Some(fail),
                rotated_to_profile,
            });
        }
        Err(err)
    }

    async fn run_prompt_with_stale_recovery(
        &self,
        client: &AcpClient,
        session_id: &str,
        blocks: Vec<ContentBlock>,
    ) -> Result<PromptResponse> {
        let idle_timeout = self.config.prompt_idle_timeout;
        let mut last_err = match client
            .prompt_with_idle_timeout(session_id, blocks.clone(), idle_timeout, || {
                self.shared.has_pending_for_session(session_id)
            })
            .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) => err,
        };
        for attempt in 0..MAX_STALE_PROMPT_RECOVERIES {
            if !is_stale_running_prompt_error(&last_err) {
                break;
            }
            tracing::warn!(
                session_id = %session_id,
                attempt = attempt + 1,
                error = %last_err,
                "ACP session rejected prompt due to stale running prompt; clearing pending prompts and sending session/cancel"
            );
            self.shared.clear_pending_for_session(session_id).await;
            let _ = client.cancel(session_id).await;
            tokio::time::sleep(Duration::from_millis(
                STALE_PROMPT_BASE_SETTLE_MS * (1_u64 << attempt),
            ))
            .await;
            match client
                .prompt_with_idle_timeout(session_id, blocks.clone(), idle_timeout, || {
                    self.shared.has_pending_for_session(session_id)
                })
                .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    /// Requests cooperative cancellation of the currently streaming prompt,
    /// releases any parked permission/question requests for `session_id`, and
    /// waits briefly for the runtime to acknowledge the stopped turn.
    pub async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await?;
        if !client
            .connection()
            .wait_for_session_idle(session_id, CANCEL_SETTLE_TIMEOUT)
            .await
        {
            tracing::debug!(
                session_id = %session_id,
                timeout_ms = CANCEL_SETTLE_TIMEOUT.as_millis(),
                "ACP session/cancel settle wait elapsed without stop acknowledgement"
            );
        }
        Ok(())
    }
}

pub(in crate::acp) struct ActiveTurnGuard<'a> {
    shared: &'a Arc<super::super::handler::SharedRouterState>,
    session_id: String,
    clear_pending_on_drop: bool,
}

impl<'a> ActiveTurnGuard<'a> {
    pub(in crate::acp) fn new(
        shared: &'a Arc<super::super::handler::SharedRouterState>,
        session_id: String,
    ) -> Self {
        Self {
            shared,
            session_id,
            clear_pending_on_drop: true,
        }
    }
}

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        let (session_remaining, total_remaining) = self.shared.leave_active_turn(&self.session_id);
        if self.clear_pending_on_drop && session_remaining == 0 {
            self.shared
                .clear_pending_for_session_on_drop(&self.session_id);
            if total_remaining == 0 {
                self.shared.clear_unowned_elicitations_on_drop();
            }
        }
    }
}

fn is_stale_running_prompt_error(err: &AcpError) -> bool {
    let AcpError::Agent { code, message, .. } = err else {
        return false;
    };
    if *code != super::super::super::protocol::codes::INTERNAL_ERROR {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("running prompt")
        && (lower.contains("waiting for a permission")
            || lower.contains("waiting for a question")
            || lower.contains("session/cancel"))
}

fn stale_prompt_failure(err: &AcpError) -> TurnOutcomeClassification {
    TurnOutcomeClassification {
        kind: TurnFailureKind::ProviderError,
        message: err.to_string(),
        code: Some("STALE_RUNNING_PROMPT".to_owned()),
        retryable: true,
        reset_at: None,
        verification_url: None,
        disposition: SessionDisposition::Broken,
        resume_with: Some("continue".to_owned()),
    }
}

pub(in crate::acp) fn classify_prompt_rpc_error(
    err: &AcpError,
) -> Option<TurnOutcomeClassification> {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let (kind, code, retryable) = if lower.contains("quota_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("usage limit")
    {
        (TurnFailureKind::QuotaExhausted, "QUOTA_EXHAUSTED", true)
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("resource_exhausted")
        || lower.contains("too many requests")
    {
        (TurnFailureKind::RateLimited, "RATE_LIMITED", true)
    } else if lower.contains("validation_required") || lower.contains("verify your") {
        (
            TurnFailureKind::ValidationRequired,
            "VALIDATION_REQUIRED",
            false,
        )
    } else {
        return None;
    };
    Some(TurnOutcomeClassification {
        kind,
        message: raw,
        code: Some(code.to_owned()),
        retryable,
        reset_at: None,
        verification_url: None,
        disposition: SessionDisposition::Reusable,
        resume_with: None,
    })
}
