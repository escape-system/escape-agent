//! Account-pool dispatch: per-style selection loops, token refunds, cooldown waits and
//! fallback-pool signalling for a single Cloud Code stream attempt.

use crate::accounts::ModelFamily;
use crate::config::SchedulingMode;
use crate::constants::HeaderStyle;
use crate::error::AntigravityError;
use crate::service::{AntigravityService, now_ms};
use escape_llm::{LlmError, LlmRequest};
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::DispatchOutcome;
use super::single::handle_single_attempt;
use super::stream::send_stream_once;

#[derive(Default)]
pub(super) struct AttemptPoolState {
    pub(super) excluded_hashes: HashSet<String>,
    pub(super) empty_excluded: HashSet<String>,
    pub(super) retried_rate_limit: HashSet<String>,
    pub(super) non_empty_error: Option<LlmError>,
    pub(super) last_error: Option<LlmError>,
}

pub(super) async fn dispatch_pool_stream(
    svc: &AntigravityService,
    request: &LlmRequest,
    style: HeaderStyle,
    override_style: Option<HeaderStyle>,
    force_strip_thinking: bool,
) -> std::result::Result<DispatchOutcome, LlmError> {
    let cfg = svc.config();
    let family = ModelFamily::from_model(&request.model.model.id);
    let started = Instant::now();
    // Cache-first prefers prompt-cache affinity while still honoring at least
    // one bounded retry window (60 s + 5 s grace) so a 60 s cooldown does not
    // immediately fail after 1 ms of HTTP elapsed time.
    let wait_budget_secs = if cfg.scheduling_mode == SchedulingMode::CacheFirst {
        cfg.max_rate_limit_wait_seconds
            .min(cfg.max_cache_first_wait_seconds.saturating_add(5))
    } else {
        cfg.max_rate_limit_wait_seconds
    };
    let max_wait = Duration::from_secs(wait_budget_secs);
    let mut state = AttemptPoolState::default();

    loop {
        let selected = svc
            .select_account_for_request_excluding_hashes(
                family,
                style,
                &request.model.model.id,
                &state.excluded_hashes,
                request.options.credential_id.as_deref(),
            )
            .map_err(|e| to_llm_error(&e))?;

        let Some(acct) = selected else {
            tracing::debug!(
                family = family.as_str(),
                style = style.as_str(),
                excluded_count = state.excluded_hashes.len(),
                empty_count = state.empty_excluded.len(),
                "antigravity: no eligible account for dispatch"
            );
            if let Some(done) = handle_pool_exhaustion(
                svc,
                family,
                style,
                &request.model.model.id,
                &mut state,
                started,
                max_wait,
                cfg.quota_fallback,
            )
            .await?
            {
                return Ok(done);
            }
            continue;
        };

        let creds = match svc
            .credentials_for_account_by_hash(&acct.account.token_hash, false)
            .await
        {
            Ok(c) => c,
            Err(err) => {
                svc.refund_token_by_hash(&acct.account.token_hash);
                state.excluded_hashes.insert(acct.account.token_hash);
                let llm_err = to_llm_error(&err);
                state.non_empty_error = Some(LlmError::Provider {
                    message: llm_err.to_string(),
                });
                state.last_error = Some(llm_err);
                continue;
            }
        };

        if cfg.request_jitter_max_ms > 0 {
            let jitter =
                escape_types::random::random_range_inclusive_u64(cfg.request_jitter_max_ms);
            if jitter > 0 {
                tokio::time::sleep(Duration::from_millis(jitter)).await;
            }
        }

        let attempt = send_stream_once(
            svc,
            request,
            &creds,
            style,
            override_style,
            force_strip_thinking,
        )
        .await;

        if let Some(outcome) = handle_single_attempt(
            svc,
            request,
            &creds.account_hash,
            family,
            style,
            override_style,
            force_strip_thinking,
            attempt,
            &mut state,
            started,
            max_wait,
        )
        .await?
        {
            return Ok(outcome);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_pool_exhaustion(
    svc: &AntigravityService,
    family: ModelFamily,
    style: HeaderStyle,
    model_id: &str,
    state: &mut AttemptPoolState,
    started: Instant,
    max_wait: Duration,
    quota_fallback: bool,
) -> std::result::Result<Option<DispatchOutcome>, LlmError> {
    match wait_when_pool_exhausted(
        svc,
        family,
        style,
        model_id,
        state,
        started,
        max_wait,
        quota_fallback,
    )
    .await?
    {
        PoolExhaustedAction::RetryAfterSleep => {
            state.excluded_hashes.clear();
            state.empty_excluded.clear();
            state.non_empty_error = None;
            Ok(None)
        }
        PoolExhaustedAction::RetryEmptyResponse => Ok(Some(DispatchOutcome::RetryEmptyResponse)),
        PoolExhaustedAction::TryFallbackPool => Ok(Some(DispatchOutcome::TryFallbackPool)),
    }
}

enum PoolExhaustedAction {
    RetryAfterSleep,
    RetryEmptyResponse,
    TryFallbackPool,
}

#[allow(clippy::too_many_arguments)]
async fn wait_when_pool_exhausted(
    svc: &AntigravityService,
    family: ModelFamily,
    style: HeaderStyle,
    model_id: &str,
    state: &mut AttemptPoolState,
    started: Instant,
    max_wait: Duration,
    quota_fallback: bool,
) -> std::result::Result<PoolExhaustedAction, LlmError> {
    if !state.empty_excluded.is_empty() && state.non_empty_error.is_none() {
        return Ok(PoolExhaustedAction::RetryEmptyResponse);
    }
    let wait_ms = svc
        .min_wait_ms(family, style, Some(model_id))
        .map_err(|e| to_llm_error(&e))?;
    let Some(wait_ms) = wait_ms else {
        return Err(state
            .non_empty_error
            .take()
            .or_else(|| state.last_error.take())
            .unwrap_or_else(|| LlmError::Provider {
                message:
                    "no usable Google Antigravity accounts configured; run `escape-agent auth login`"
                        .to_owned(),
            }));
    };

    // Pool-state diagnostics stay in the log; the surfaced message must not leak the raw
    // per-account provider sentence when the real cause is "every account is cooling".
    if let Some(err) = state.last_error.as_ref() {
        tracing::debug!(error = %err, family = family.as_str(), "antigravity: pool exhausted");
    }

    if wait_ms <= 0 && !state.excluded_hashes.is_empty() {
        if quota_fallback && family == ModelFamily::Gemini {
            return Ok(PoolExhaustedAction::TryFallbackPool);
        }
        return Err(state.non_empty_error.take().unwrap_or_else(|| LlmError::Provider {
            message: format!(
                "all Antigravity accounts are cooling down until {} (every eligible account already failed this request)",
                now_ms()
            ),
        }));
    }

    let wait_dur = Duration::from_millis(u64::try_from(wait_ms.max(0)).unwrap_or(0));
    if wait_dur.is_zero() || started.elapsed() + wait_dur > max_wait {
        if quota_fallback && family == ModelFamily::Gemini {
            return Ok(PoolExhaustedAction::TryFallbackPool);
        }
        let until_ms = now_ms().saturating_add(wait_ms.max(0));
        return Err(LlmError::Provider {
            message: format!(
                "all Antigravity accounts are cooling down until {until_ms} (next reset in {}s, exceeds the per-turn wait budget)",
                wait_dur.as_secs()
            ),
        });
    }

    tokio::time::sleep(wait_dur).await;
    Ok(PoolExhaustedAction::RetryAfterSleep)
}

fn to_llm_error(err: &AntigravityError) -> LlmError {
    LlmError::Provider {
        message: err.to_string(),
    }
}
