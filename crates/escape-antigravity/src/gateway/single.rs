//! Single-attempt outcome bookkeeping: marks accounts healthy/limited, refunds the token
//! bucket and translates upstream failures into pool exclusions.

use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;
use crate::service::AntigravityService;
use escape_llm::{LlmError, LlmRequest};
use std::time::{Duration, Instant};

use super::pool::AttemptPoolState;
use super::stream::send_stream_once;
use super::{DispatchOutcome, SingleAttempt};

fn set_non_empty_error(state: &mut AttemptPoolState, message: String) {
    state.non_empty_error = Some(LlmError::Provider {
        message: message.clone(),
    });
    state.last_error = Some(LlmError::Provider { message });
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
pub(super) async fn handle_single_attempt(
    svc: &AntigravityService,
    request: &LlmRequest,
    initial_account_hash: &str,
    family: ModelFamily,
    style: HeaderStyle,
    override_style: Option<HeaderStyle>,
    force_strip_thinking: bool,
    initial_attempt: SingleAttempt,
    state: &mut AttemptPoolState,
    started: Instant,
    max_wait: Duration,
) -> std::result::Result<Option<DispatchOutcome>, LlmError> {
    let mut attempt = initial_attempt;
    let mut active_hash = initial_account_hash.to_owned();
    let mut retried_401 = false;

    loop {
        match attempt {
            SingleAttempt::Ready(stream) => {
                svc.mark_success_by_hash(&active_hash);
                return Ok(Some(DispatchOutcome::Stream(stream)));
            }
            SingleAttempt::RetryStripThinking => {
                svc.refund_token_by_hash(&active_hash);
                tracing::warn!(
                    account_hash = %active_hash,
                    family = family.as_str(),
                    style = style.as_str(),
                    outcome = "retry_strip_thinking",
                    "antigravity: refunded token bucket for non-upstream retry"
                );
                return Ok(Some(DispatchOutcome::RetryStripThinking));
            }
            SingleAttempt::RetryEmptyResponse => {
                svc.refund_token_by_hash(&active_hash);
                state.excluded_hashes.insert(active_hash.clone());
                state.empty_excluded.insert(active_hash.clone());
                state.last_error = Some(LlmError::Provider {
                    message: format!("Cloud Code account {active_hash} returned an empty response"),
                });
                tracing::warn!(
                    account_hash = %active_hash,
                    family = family.as_str(),
                    style = style.as_str(),
                    outcome = "retry_empty_response",
                    "antigravity: refunded token bucket and rotating away from empty account"
                );
                return Ok(None);
            }
            SingleAttempt::Unauthorized => {
                if !retried_401
                    && let Ok(fresh) = svc
                        .credentials_for_account_by_hash(&active_hash, true)
                        .await
                {
                    retried_401 = true;
                    active_hash.clone_from(&fresh.account_hash);
                    attempt = send_stream_once(
                        svc,
                        request,
                        &fresh,
                        style,
                        override_style,
                        force_strip_thinking,
                    )
                    .await;
                    continue;
                }
                state.excluded_hashes.insert(active_hash);
                set_non_empty_error(state, "upstream rejected OAuth token (HTTP 401)".to_owned());
                return Ok(None);
            }
            SingleAttempt::ValidationRequired { reason, url, body } => {
                svc.mark_verification_required_by_hash(&active_hash, Some(reason), url.clone());
                state.excluded_hashes.insert(active_hash);
                set_non_empty_error(
                    state,
                    format!(
                        "Google account verification required (403 validation_required){}: {body}",
                        url.as_deref()
                            .map(|u| format!(" ({u})"))
                            .unwrap_or_default()
                    ),
                );
                return Ok(None);
            }
            SingleAttempt::RateLimited {
                reason,
                retry_after_ms,
                status,
                body,
            } => {
                let delay = svc.mark_rate_limited_by_hash(
                    &active_hash,
                    family,
                    style,
                    Some(&request.model.model.id),
                    reason,
                    retry_after_ms,
                );
                // `status == 200` means the failure arrived in-band in an SSE error frame
                // (`{"error":{"message":…}}`), not as an HTTP status line; name it that way so
                // diagnostics never pretend upstream answered with a 200-rate-limit.
                let msg = if status == 200 {
                    format!("Cloud Code in-band {reason:?}: {body}")
                } else {
                    format!("Cloud Code HTTP {status} ({reason:?}, cooldown {delay}ms): {body}")
                };
                set_non_empty_error(state, msg);
                let switch_first = svc.config().switch_on_first_rate_limit;
                let dur = Duration::from_millis(u64::try_from(delay.max(0)).unwrap_or(1000));
                if !switch_first
                    && state.retried_rate_limit.insert(active_hash.clone())
                    && started.elapsed() + dur <= max_wait
                {
                    tokio::time::sleep(dur).await;
                    return Ok(None);
                }
                state.excluded_hashes.insert(active_hash);
                return Ok(None);
            }
            SingleAttempt::RetryableFailure { status, body } => {
                let _ = svc.mark_failure_by_hash(&active_hash);
                state.excluded_hashes.insert(active_hash);
                set_non_empty_error(
                    state,
                    format!("Cloud Code transient error (HTTP {status}): {body}"),
                );
                return Ok(None);
            }
            SingleAttempt::Fatal(err) => return Err(err),
        }
    }
}
