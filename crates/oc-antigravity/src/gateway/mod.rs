//! `oc_llm::LlmTransportHook` implementation routing Google/Antigravity model requests
//! through Cloud Code Assist (`daily-cloudcode-pa.googleapis.com` / `cloudcode-pa.googleapis.com`)
//! with multi-account failover, token refresh, thinking recovery, dual-pool fallback, and
//! empty-response retries.

mod pool;
mod single;
mod stream;
mod validation;

#[cfg(test)]
mod tests;

use crate::accounts::ModelFamily;
use crate::constants::{ANTIGRAVITY_PROVIDER_ID, HeaderStyle};
use crate::rotation::RateLimitReason;
use crate::service::AntigravityService;
use crate::transform::model_resolver::resolve_antigravity_model;
use oc_llm::{
    Catalog, HookStreamFuture, LlmError, LlmRequest, LlmStream, LlmTransportHook, ModelInfo,
    ResolvedModel,
};
use pool::dispatch_pool_stream;
use std::time::Duration;

enum DispatchOutcome {
    Stream(LlmStream),
    RetryStripThinking,
    RetryEmptyResponse,
    TryFallbackPool,
}

enum SingleAttempt {
    Ready(LlmStream),
    RetryStripThinking,
    RetryEmptyResponse,
    Unauthorized,
    ValidationRequired {
        reason: String,
        url: Option<String>,
        body: String,
    },
    RateLimited {
        reason: RateLimitReason,
        retry_after_ms: Option<i64>,
        status: u16,
        body: String,
    },
    RetryableFailure {
        status: u16,
        body: String,
    },
    Fatal(LlmError),
}

impl LlmTransportHook for AntigravityService {
    fn handles(&self, request: &LlmRequest) -> bool {
        if !request
            .model
            .provider
            .id
            .eq_ignore_ascii_case(ANTIGRAVITY_PROVIDER_ID)
        {
            return false;
        }

        let model_id = request.model.model.id.trim();
        if model_id.starts_with("antigravity-") || model_id.to_ascii_lowercase().contains("claude")
        {
            return true;
        }

        if request
            .model
            .base_url
            .contains("cloudcode-pa.googleapis.com")
        {
            return true;
        }

        if self.account_count() == 0 {
            return false;
        }

        // Standard Gemini model IDs route through Antigravity/Gemini CLI OAuth pool
        // unless an explicit non-OAuth Google API key (e.g. `AIza...` or test key) is supplied.
        match request
            .options
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => true,
            Some(key) => key.starts_with("ya29."),
        }
    }

    fn stream(&self, request: LlmRequest) -> HookStreamFuture {
        let svc = self.clone();
        Box::pin(async move { execute_antigravity_stream(svc, request).await })
    }

    fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        self.resolve_catalog_model(catalog, reference)
    }

    fn dynamic_models(&self) -> Vec<ModelInfo> {
        self.antigravity_model_infos()
    }
}

/// Outcome of one empty-response observation for a single style/pool.
#[derive(Debug, PartialEq, Eq)]
enum EmptyRetry {
    /// Retry this pool after `backoff_ms`.
    Backoff { backoff_ms: u64 },
    /// This pool's budget is exhausted; surface the canonical error.
    Exhausted { attempts: u32 },
}

/// Pure decision helper so backoff growth and per-pool isolation are testable
/// without driving a real HTTP stream. `attempts` is this pool's own counter.
fn record_empty_attempt(cfg: &crate::config::AntigravityConfig, attempts: &mut u32) -> EmptyRetry {
    *attempts += 1;
    let max = cfg.empty_response_max_attempts.max(1);
    if *attempts < max {
        EmptyRetry::Backoff {
            backoff_ms: cfg.empty_response_backoff_ms(*attempts - 1),
        }
    } else {
        EmptyRetry::Exhausted {
            attempts: *attempts,
        }
    }
}

async fn execute_antigravity_stream(
    svc: AntigravityService,
    request: LlmRequest,
) -> std::result::Result<LlmStream, LlmError> {
    let cfg = svc.config();
    let variant = request.model.variant.as_ref().map(|v| v.id.as_str());
    let initial = resolve_antigravity_model(&request.model.model.id, variant, cfg.cli_first);

    let mut styles = vec![initial.header_style];
    if cfg.quota_fallback && initial.family == ModelFamily::Gemini {
        let fallback = match initial.header_style {
            HeaderStyle::Antigravity => HeaderStyle::GeminiCli,
            HeaderStyle::GeminiCli => HeaderStyle::Antigravity,
        };
        styles.push(fallback);
    }

    // Empty-response attempts are tracked per header style/pool: exhausting the
    // primary pool's attempts must not consume the fallback pool's budget.
    let mut empty_attempts: Vec<u32> = vec![0; styles.len()];
    let mut strip_thinking = false;
    let mut thinking_retried = false;
    let mut start_idx: usize = 0;

    loop {
        let mut last_err: Option<LlmError> = None;
        for (idx, &style) in styles.iter().enumerate().skip(start_idx) {
            let allow_override = idx > 0 || (cfg.cli_first && style != initial.header_style);
            let override_style = allow_override.then_some(style);
            match dispatch_pool_stream(&svc, &request, style, override_style, strip_thinking).await
            {
                Ok(DispatchOutcome::Stream(stream)) => return Ok(stream),
                Ok(DispatchOutcome::RetryStripThinking) => {
                    if !thinking_retried {
                        thinking_retried = true;
                        strip_thinking = true;
                        last_err = None;
                        start_idx = idx;
                        break;
                    }
                    last_err = Some(LlmError::Provider {
                        message: "thinking block ordering error persisted after recovery"
                            .to_owned(),
                    });
                }
                Ok(DispatchOutcome::RetryEmptyResponse) => {
                    match record_empty_attempt(&cfg, &mut empty_attempts[idx]) {
                        // Exponential backoff: base * 2^(attempts-1), capped.
                        EmptyRetry::Backoff { backoff_ms } => {
                            tracing::warn!(
                                attempt = empty_attempts[idx],
                                max_attempts = cfg.empty_response_max_attempts,
                                style = style.as_str(),
                                pool_index = idx,
                                backoff_ms,
                                exhausted = false,
                                "antigravity: empty stream retry"
                            );
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            last_err = None;
                            start_idx = idx;
                            break;
                        }
                        EmptyRetry::Exhausted { attempts } => {
                            tracing::warn!(
                                attempt = attempts,
                                max_attempts = cfg.empty_response_max_attempts,
                                style = style.as_str(),
                                pool_index = idx,
                                exhausted = true,
                                "antigravity: empty stream attempts exhausted"
                            );
                            let err = LlmError::Provider {
                                message: format!(
                                    "Cloud Code returned an empty response after {attempts} attempts"
                                ),
                            };
                            if idx + 1 < styles.len() {
                                last_err = Some(err);
                                start_idx = idx + 1;
                                continue;
                            }
                            return Err(err);
                        }
                    }
                }
                Ok(DispatchOutcome::TryFallbackPool) => {
                    start_idx = idx + 1;
                    last_err = Some(LlmError::Provider {
                        message: format!("pool `{}` exhausted", style.as_str()),
                    });
                }
                Err(err) => {
                    start_idx = idx + 1;
                    last_err = Some(err);
                }
            }
        }

        if let Some(err) = last_err {
            return Err(err);
        }
    }
}
