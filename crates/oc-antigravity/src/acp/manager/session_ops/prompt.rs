//! Prompt execution, broken-session recovery, and turn cancellation for [`AntigravityAcpManager`].

use std::sync::Arc;
use std::time::Duration;

use super::super::super::error::{AcpError, Result};
use super::super::super::outcome::{
    PromptOutcomeBaseline, SessionDisposition, TurnFailureKind, TurnOutcomeClassification,
};
use super::super::super::protocol::PromptResponse;
use super::super::AntigravityAcpManager;
use super::super::attachments::prepare_prompt_blocks;
use super::super::types::{AcpManagerEvent, AcpPromptOutcome, PromptAttachment};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);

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
        let prev_active_turn = self
            .shared
            .active_turn_session_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(effective_id.clone());
        let _active_turn_guard = ActiveTurnGuard {
            slot: &self.shared.active_turn_session_id,
            session_id: effective_id.clone(),
            prev: prev_active_turn,
        };
        let prompt_result = client.prompt(&effective_id, blocks, PROMPT_TIMEOUT).await;
        // Drain all buffered session/update notifications (including spawn_blocking
        // diff normalization) before emitting TurnCompleted/TurnFailed or returning.
        self.flush_update_pump().await;
        let resp: PromptResponse = match prompt_result {
            Ok(resp) => resp,
            Err(err) => {
                if let Some(fail) = classify_prompt_rpc_error(&err) {
                    self.shared.emit(AcpManagerEvent::TurnFailed {
                        session_id: effective_id.clone(),
                        failure: fail.clone(),
                    });
                    let rotated_to_profile = self
                        .handle_turn_failure_rotation(
                            &turn_profile_id,
                            fail.kind,
                            fail.reset_at.as_deref(),
                        )
                        .await;
                    return Ok(AcpPromptOutcome {
                        session_id: effective_id,
                        stop_reason: "error".to_owned(),
                        recovered_from_broken,
                        failure: Some(fail),
                        rotated_to_profile,
                    });
                }
                return Err(err);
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

    /// Requests cooperative cancellation of the currently streaming prompt.
    pub async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await
    }
}

struct ActiveTurnGuard<'a> {
    slot: &'a std::sync::RwLock<Option<String>>,
    session_id: String,
    prev: Option<String>,
}

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_deref() == Some(self.session_id.as_str()) {
            *guard = self.prev.take();
        }
    }
}

fn classify_prompt_rpc_error(err: &AcpError) -> Option<TurnOutcomeClassification> {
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
