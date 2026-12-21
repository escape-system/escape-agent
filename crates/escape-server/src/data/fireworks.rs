//! Fireworks AI / Nexus account verification and Signals API routes.
//!
//! - `GET /api/provider/fireworks/account`
//! - `POST /api/provider/fireworks/signals`
//!
//! Signals cannot be read back through the Fireworks API, so no read endpoint
//! is exposed. API key material is never logged or returned in responses.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::routing::{get, post};
use axum::{Json, Router};
use escape_llm::{
    FIREWORKS_INFERENCE_BASE, FIREWORKS_PROVIDER_ID, FireworksSignal, LlmError,
    fireworks_control_base_url, resolve_fireworks_base_url, send_signals, strip_accounts_prefix,
    verify_account_id,
};
use escape_types::{ApiError, DataEnvelope, now_millis};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use crate::AppState;
use crate::data::quotas::{resolve_provider_api_key, resolve_provider_base_url};
use crate::data::schema_error;
use crate::error::ErrorResponse;

const ACCOUNT_CACHE_TTL_MS: i64 = 5 * 60_000;

/// In-memory cache of `/verifyApiKey` results keyed by SHA-256 fingerprint of
/// `(control_base_url, api_key)` — raw key material is never stored.
#[derive(Debug, Default)]
pub struct FireworksAccountCache {
    entries: RwLock<BTreeMap<String, CachedAccount>>,
}

#[derive(Debug, Clone)]
struct CachedAccount {
    account_id: String,
    fetched_at_ms: i64,
}

impl FireworksAccountCache {
    async fn get(&self, key: &str, now_ms: i64) -> Option<String> {
        let guard = self.entries.read().await;
        let entry = guard.get(key)?;
        (now_ms.saturating_sub(entry.fetched_at_ms) < ACCOUNT_CACHE_TTL_MS)
            .then(|| entry.account_id.clone())
    }

    async fn insert(&self, key: String, account_id: String, now_ms: i64) {
        let mut guard = self.entries.write().await;
        guard.insert(
            key,
            CachedAccount {
                account_id,
                fetched_at_ms: now_ms,
            },
        );
    }
}

/// Protected Fireworks / Nexus control routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/provider/fireworks/account", get(get_account))
        .route("/api/provider/fireworks/signals", post(post_signals))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireworksAccountBody {
    #[serde(rename = "accountID")]
    account_id: String,
    region: String,
    #[serde(rename = "baseURL")]
    base_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum SignalsRequest {
    Batch { signals: Vec<FireworksSignal> },
    Single(FireworksSignal),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireworksSignalsBody {
    accepted: bool,
    #[serde(rename = "accountID")]
    account_id: String,
    count: usize,
}

struct ResolvedFireworksTarget {
    api_key: String,
    control_base: String,
    region: String,
    configured_account_id: Option<String>,
}

async fn resolve_target(state: &AppState) -> Result<ResolvedFireworksTarget, ErrorResponse> {
    let credentials = match state.store() {
        Some(store) => store.list_credentials().await?,
        None => Vec::new(),
    };
    let catalog = state.catalog();
    let config = state.config().map(std::sync::Arc::as_ref);
    let api_key = resolve_provider_api_key(
        FIREWORKS_PROVIDER_ID,
        catalog.as_deref(),
        config,
        &credentials,
    )
    .or_else(|| resolve_provider_api_key("fireworks", catalog.as_deref(), config, &credentials))
    .ok_or_else(|| {
        ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "No Fireworks AI API key is configured (set FIREWORKS_API_KEY or connect fireworks-ai)",
        ))
    })?;

    let settings = fireworks_settings(config);
    let configured_account_id = settings
        .get("accountId")
        .or_else(|| settings.get("accountID"))
        .and_then(Value::as_str)
        .map(strip_accounts_prefix)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let inference_base =
        resolve_provider_base_url(FIREWORKS_PROVIDER_ID, catalog.as_deref(), config)
            .or_else(|| resolve_provider_base_url("fireworks", catalog.as_deref(), config))
            .unwrap_or_else(|| FIREWORKS_INFERENCE_BASE.to_owned());
    let regional_base = resolve_fireworks_base_url(&inference_base, &settings);
    let control_base = settings
        .get("signalsBaseURL")
        .or_else(|| settings.get("signalsBaseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(
            || fireworks_control_base_url(&regional_base),
            fireworks_control_base_url,
        );
    let region = if control_base
        .to_ascii_lowercase()
        .contains("://us.api.fireworks.ai")
        || settings
            .get("region")
            .and_then(Value::as_str)
            .is_some_and(|r| r.trim().eq_ignore_ascii_case("us"))
    {
        "us".to_owned()
    } else {
        "default".to_owned()
    };

    Ok(ResolvedFireworksTarget {
        api_key,
        control_base,
        region,
        configured_account_id,
    })
}

fn fireworks_settings(config: Option<&escape_config::ConfigService>) -> Map<String, Value> {
    let Some(merged) = config.map(escape_config::ConfigService::merged) else {
        return Map::new();
    };
    merged
        .pointer("/providers/fireworks-ai/settings")
        .or_else(|| merged.pointer("/providers/fireworks/settings"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn cache_fingerprint(control_base: &str, api_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(control_base.as_bytes());
    hasher.update(b"\0");
    hasher.update(api_key.as_bytes());
    format!("{:x}", hasher.finalize())
}

async fn resolve_account_id(
    state: &AppState,
    target: &ResolvedFireworksTarget,
) -> Result<String, ErrorResponse> {
    let key = cache_fingerprint(&target.control_base, &target.api_key);
    let now_ms = now_millis();
    if let Some(cached) = state.fireworks_account_cache().get(&key, now_ms).await {
        return Ok(cached);
    }
    let llm = state.llm().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "LLM HTTP client not available",
        ))
    })?;
    let account_id = verify_account_id(llm.http_client(), &target.control_base, &target.api_key)
        .await
        .map_err(map_llm_error)?;
    state
        .fireworks_account_cache()
        .insert(key, account_id.clone(), now_ms)
        .await;
    Ok(account_id)
}

fn map_llm_error(error: LlmError) -> ErrorResponse {
    let api = match error {
        LlmError::InvalidRequest { message } => ApiError::new(400, "InvalidRequestError", message),
        LlmError::Http {
            status, message, ..
        } => {
            let status = if (400..=599).contains(&status) {
                status
            } else {
                502
            };
            ApiError::new(status, "ProviderError", message)
        }
        other => ApiError::new(502, "ProviderError", other.to_string()),
    };
    ErrorResponse::from(api)
}

/// `GET /api/provider/fireworks/account`
pub async fn get_account(
    State(state): State<AppState>,
) -> Result<Json<DataEnvelope<FireworksAccountBody>>, ErrorResponse> {
    let target = resolve_target(&state).await?;
    let account_id = resolve_account_id(&state, &target).await?;
    Ok(Json(DataEnvelope::new(FireworksAccountBody {
        account_id,
        region: target.region,
        base_url: target.control_base,
    })))
}

/// `POST /api/provider/fireworks/signals`
pub async fn post_signals(
    State(state): State<AppState>,
    body: Result<Json<SignalsRequest>, JsonRejection>,
) -> Result<Json<DataEnvelope<FireworksSignalsBody>>, ErrorResponse> {
    let Json(req) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let signals = match req {
        SignalsRequest::Batch { signals } => signals,
        SignalsRequest::Single(signal) => vec![signal],
    };
    if signals.is_empty() {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "at least one signal is required",
        )));
    }
    if signals.len() > escape_llm::MAX_SIGNALS_BATCH {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            format!(
                "Fireworks signals:batch accepts at most {} signals per request (got {})",
                escape_llm::MAX_SIGNALS_BATCH,
                signals.len()
            ),
        )));
    }
    for signal in &signals {
        signal.validate().map_err(map_llm_error)?;
    }

    let target = resolve_target(&state).await?;
    let account_id = match target.configured_account_id.clone() {
        Some(id) => id,
        None => resolve_account_id(&state, &target).await?,
    };
    let llm = state.llm().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "LLM HTTP client not available",
        ))
    })?;
    send_signals(
        llm.http_client(),
        &target.control_base,
        &target.api_key,
        &account_id,
        &signals,
    )
    .await
    .map_err(map_llm_error)?;
    Ok(Json(DataEnvelope::new(FireworksSignalsBody {
        accepted: true,
        account_id,
        count: signals.len(),
    })))
}
