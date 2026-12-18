use std::path::Path;
use std::sync::Arc;

pub(crate) fn antigravity_legacy_oauth_enabled(config: &escape_config::ConfigService) -> bool {
    let env_enabled = std::env::var("ESCAPE_ALLOW_ANTIGRAVITY_OAUTH").is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    });
    let cfg_enabled = config
        .merged()
        .pointer("/antigravity/allow_legacy_consumer_oauth")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    env_enabled || cfg_enabled
}

pub(in crate::bootstrap) fn configure_provider_rate_limits(
    client: &escape_llm::LlmClient,
    config: &escape_config::ConfigService,
) {
    if let Some(providers) = config
        .merged()
        .get("providers")
        .and_then(serde_json::Value::as_object)
    {
        for (provider_id, entry) in providers {
            let Some(rl) = entry
                .get("rate_limit")
                .or_else(|| entry.get("rateLimit"))
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            let rpm = rl
                .get("rpm")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let tpm = rl
                .get("tpm")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let spend_cap = rl
                .get("spend_cap_10m_usd")
                .or_else(|| rl.get("spendCap10mUsd"))
                .and_then(serde_json::Value::as_f64);
            let max_conc = rl
                .get("max_concurrent")
                .or_else(|| rl.get("maxConcurrent"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if rpm > 0 || tpm > 0 || spend_cap.is_some() || max_conc.is_some() {
                let mut policy = escape_llm::RateLimitPolicy::new(rpm, tpm, spend_cap);
                policy.max_concurrent = max_conc;
                client.set_rate_limit_policy(provider_id, policy);
            }
        }
    }
    client.apply_default_rate_policies(escape_llm::registry::builtin_registry());
}

pub(in crate::bootstrap) async fn open_legacy_antigravity(
    store: &Arc<escape_store::Store>,
    catalog: &mut escape_llm::Catalog,
    config: &escape_config::ConfigService,
    directory: &Path,
) -> Option<Arc<escape_antigravity::AntigravityService>> {
    if !antigravity_legacy_oauth_enabled(config) {
        return None;
    }
    tracing::warn!(
        "legacy consumer Antigravity OAuth gateway enabled via opt-in; \
         prefer Paid Gemini API (`GEMINI_API_KEY`), Vertex AI (`google-vertex`), or `escape-agent auth acp` / `escape-agent mcp` to avoid ToS bans"
    );
    match escape_antigravity::AntigravityService::open(
        Some(Arc::clone(store)),
        None,
        Some(directory.to_path_buf()),
        escape_antigravity::AntigravityEndpoints::default(),
    )
    .await
    {
        Ok(svc) => {
            svc.overlay_catalog(catalog);
            Some(Arc::new(svc))
        }
        Err(error) => {
            tracing::warn!(%error, "Antigravity service unavailable");
            None
        }
    }
}

pub(in crate::bootstrap) fn apply_cached_nous_models(catalog: &mut escape_llm::Catalog) -> bool {
    let Some(Ok(body)) =
        escape_llm::catalog::refresh::read_cache(&escape_llm::catalog::refresh::nous_cache_path())
    else {
        return false;
    };
    let Ok(models) = escape_llm::catalog::refresh::parse_nous_models(&body) else {
        return false;
    };
    catalog.upsert_provider(escape_llm::catalog::refresh::default_nous_provider());
    catalog.upsert_provider_models(models);
    true
}

pub(in crate::bootstrap) fn apply_cached_opencode_go_models(
    catalog: &mut escape_llm::Catalog,
) -> bool {
    let Some(Ok(body)) = escape_llm::catalog::refresh::read_cache(
        &escape_llm::catalog::refresh::opencode_go_cache_path(),
    ) else {
        return false;
    };
    let Ok(models) = escape_llm::catalog::refresh::parse_provider_models(
        &body,
        escape_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
    ) else {
        return false;
    };
    escape_llm::catalog::refresh::apply_provider_models(
        catalog,
        escape_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
        models,
    );
    true
}
