use std::path::Path;
use std::sync::Arc;

use oc_server::AppState;
use tokio_util::sync::CancellationToken;

pub(crate) fn antigravity_legacy_oauth_enabled(config: &oc_config::ConfigService) -> bool {
    let env_enabled = std::env::var("OC_ALLOW_ANTIGRAVITY_OAUTH").is_ok_and(|raw| {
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

pub(super) fn configure_provider_rate_limits(
    client: &oc_llm::LlmClient,
    config: &oc_config::ConfigService,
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
                let mut policy = oc_llm::RateLimitPolicy::new(rpm, tpm, spend_cap);
                policy.max_concurrent = max_conc;
                client.set_rate_limit_policy(provider_id, policy);
            }
        }
    }
    client.apply_default_rate_policies(oc_llm::registry::builtin_registry());
}

pub(super) async fn open_legacy_antigravity(
    store: &Arc<oc_store::Store>,
    catalog: &mut oc_llm::Catalog,
    config: &oc_config::ConfigService,
    directory: &Path,
) -> Option<Arc<oc_antigravity::AntigravityService>> {
    if !antigravity_legacy_oauth_enabled(config) {
        return None;
    }
    tracing::warn!(
        "legacy consumer Antigravity OAuth gateway enabled via opt-in; \
         prefer Paid Gemini API (`GEMINI_API_KEY`), Vertex AI (`google-vertex`), or `opencode auth acp` / `opencode mcp` to avoid ToS bans"
    );
    match oc_antigravity::AntigravityService::open(
        Some(Arc::clone(store)),
        None,
        Some(directory.to_path_buf()),
        oc_antigravity::AntigravityEndpoints::default(),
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

pub(super) fn apply_cached_nous_models(catalog: &mut oc_llm::Catalog) -> bool {
    let Some(Ok(body)) =
        oc_llm::catalog::refresh::read_cache(&oc_llm::catalog::refresh::nous_cache_path())
    else {
        return false;
    };
    let Ok(models) = oc_llm::catalog::refresh::parse_nous_models(&body) else {
        return false;
    };
    catalog.upsert_provider(oc_llm::catalog::refresh::default_nous_provider());
    catalog.upsert_provider_models(models);
    true
}

pub(super) fn apply_cached_opencode_go_models(catalog: &mut oc_llm::Catalog) -> bool {
    let Some(Ok(body)) =
        oc_llm::catalog::refresh::read_cache(&oc_llm::catalog::refresh::opencode_go_cache_path())
    else {
        return false;
    };
    let Ok(models) = oc_llm::catalog::refresh::parse_provider_models(
        &body,
        oc_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
    ) else {
        return false;
    };
    oc_llm::catalog::refresh::apply_provider_models(
        catalog,
        oc_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
        models,
    );
    true
}

pub(super) fn spawn_catalog_refresh_loop(
    cell: Arc<oc_llm::CatalogCell>,
    state: AppState,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        let mut first = true;
        let mut conditional = false;
        let mut last_full = std::time::Instant::now();
        loop {
            let delay = if first {
                oc_llm::catalog::refresh::BOOT_DELAY
            } else if conditional {
                oc_llm::catalog::refresh::CONDITIONAL_REFRESH_INTERVAL
            } else {
                oc_llm::catalog::refresh::REFRESH_INTERVAL
            };
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = shutdown.cancelled() => break,
            }
            let force_full =
                first || last_full.elapsed() >= oc_llm::catalog::refresh::REFRESH_INTERVAL;
            let outcome = refresh_catalog_once(&cell, &state, force_full).await;
            if force_full {
                last_full = std::time::Instant::now();
            }
            if let Some(value) = outcome.conditional {
                conditional = value;
            }
            first = false;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            oc_alloc::purge_idle_memory();
        }
    });
}

fn validate_live_catalog(
    parsed: Result<oc_llm::Catalog, oc_llm::LlmError>,
) -> Option<oc_llm::Catalog> {
    match parsed {
        Ok(live) if oc_llm::catalog::refresh::is_plausible(&live) => Some(live),
        Ok(live) => {
            tracing::warn!(
                models = live.models().len(),
                "model catalog publish rejected: too few models"
            );
            None
        }
        Err(error) => {
            tracing::warn!(%error, "model catalog publish rejected");
            None
        }
    }
}

/// Result of one conditional fetch of the published catalog.
enum CatalogPoll {
    /// A fresh body was received (and cached).
    Modified(String),
    /// Upstream answered `304 Not Modified`; the cached body stays current.
    NotModified,
    /// Fetch, parse or HTTP status failed; keep serving the current catalog.
    Failed,
}

struct RefreshFetch {
    catalog: CatalogPoll,
    opencode_go: Option<Vec<oc_llm::ModelInfo>>,
    nous: Option<Vec<oc_llm::ModelInfo>>,
    conditional: Option<bool>,
}

/// What one refresh pass did, so the loop can pick the next poll interval.
#[derive(Clone, Copy, Default)]
struct RefreshOutcome {
    published: bool,
    /// `Some(true)` when the catalog endpoint answered with `ETag` support
    /// (`304` or a body carrying an `ETag`), `None` when the check failed.
    conditional: Option<bool>,
}

async fn fetch_refresh_bodies(models_url: &str, force_full: bool) -> RefreshFetch {
    let models_cache = oc_llm::catalog::refresh::cache_path();
    let client = oc_llm::catalog::refresh::transient_client();
    // Only send `If-None-Match` while a cached body exists: a `304` is useful
    // only when there is a matching body to keep serving.
    let cached_body = matches!(
        oc_llm::catalog::refresh::read_cache(&models_cache),
        Some(Ok(_))
    );
    let cached_etag = cached_body
        .then(|| oc_llm::catalog::refresh::read_cache_etag(&models_cache))
        .flatten();
    let (catalog, conditional) = match oc_llm::catalog::refresh::fetch_live_conditional(
        &client,
        models_url,
        cached_etag.as_deref(),
    )
    .await
    {
        Ok(oc_llm::catalog::refresh::LiveFetch::NotModified) => {
            (CatalogPoll::NotModified, Some(true))
        }
        Ok(oc_llm::catalog::refresh::LiveFetch::Modified { body, etag }) => {
            if let Err(error) = oc_llm::catalog::refresh::write_cache(&models_cache, &body) {
                tracing::warn!(%error, "model catalog cache write failed");
            }
            let supported = etag.is_some();
            if let Err(error) =
                oc_llm::catalog::refresh::write_cache_etag(&models_cache, etag.as_deref())
            {
                tracing::debug!(%error, "model catalog etag cache write failed");
            }
            (CatalogPoll::Modified(body), Some(supported))
        }
        Err(error) => {
            tracing::debug!(%error, "model catalog refresh failed");
            (CatalogPoll::Failed, None)
        }
    };

    let go_url = oc_llm::catalog::refresh::opencode_go_models_url();
    let go_cache = oc_llm::catalog::refresh::opencode_go_cache_path();
    let opencode_go = match oc_llm::catalog::refresh::fetch_opencode_go_models_with_body(
        &client, &go_url,
    )
    .await
    {
        Ok((body, models)) => {
            let unchanged = matches!(
                oc_llm::catalog::refresh::read_cache(&go_cache),
                Some(Ok(previous)) if previous == body
            );
            if unchanged {
                None
            } else {
                if let Err(error) = oc_llm::catalog::refresh::write_cache(&go_cache, &body) {
                    tracing::debug!(%error, "opencode-go model list cache write failed");
                }
                Some(models)
            }
        }
        Err(error) => {
            tracing::debug!(%error, "opencode-go model list refresh failed");
            None
        }
    };

    // The `nous` feed is only meaningful on a full pass or when the published
    // catalog changed; skipping it on an unchanged fast poll keeps the 5 min
    // ETag check cheap.
    let fetch_nous = force_full || matches!(catalog, CatalogPoll::Modified(_));
    let nous = if fetch_nous {
        let nous_cache = oc_llm::catalog::refresh::nous_cache_path();
        match oc_llm::catalog::refresh::fetch_nous_models_now(&client).await {
            Ok((body, models)) => {
                let unchanged = matches!(
                    oc_llm::catalog::refresh::read_cache(&nous_cache),
                    Some(Ok(previous)) if previous == body
                );
                if unchanged {
                    None
                } else {
                    if let Err(error) = oc_llm::catalog::refresh::write_cache(&nous_cache, &body) {
                        tracing::debug!(%error, "nous catalog cache write failed");
                    }
                    Some(models)
                }
            }
            Err(error) => {
                tracing::debug!(%error, "nous model catalog refresh failed");
                None
            }
        }
    } else {
        None
    };

    RefreshFetch {
        catalog,
        opencode_go,
        nous,
        conditional,
    }
}

#[allow(clippy::too_many_lines)]
fn run_catalog_refresh_sync(
    cell: &oc_llm::CatalogCell,
    models_url: &str,
    credentials: &[serde_json::Value],
    config: Option<&oc_config::ConfigService>,
    antigravity: Option<&oc_antigravity::AntigravityService>,
    antigravity_acp: Option<&oc_antigravity::acp::AntigravityAcpManager>,
    force_full: bool,
) -> RefreshOutcome {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
    else {
        return RefreshOutcome::default();
    };

    let RefreshFetch {
        catalog,
        opencode_go: go_models,
        nous: nous_models,
        conditional,
    } = rt.block_on(fetch_refresh_bodies(models_url, force_full));
    let catalog_changed = matches!(catalog, CatalogPoll::Modified(_));
    let live_ok = matches!(catalog, CatalogPoll::Modified(_) | CatalogPoll::NotModified);
    let feed_changed = go_models.is_some() || nous_models.is_some();
    // Fast conditional poll: 304 and unchanged feeds mean there is nothing to
    // rebuild, swap or announce.
    if !catalog_changed && !feed_changed && !force_full {
        rt.shutdown_timeout(std::time::Duration::from_millis(200));
        return RefreshOutcome {
            published: false,
            conditional,
        };
    }
    let live_body = match catalog {
        CatalogPoll::Modified(body) => Some(body),
        CatalogPoll::NotModified | CatalogPoll::Failed => None,
    };
    let had_raw_payloads = live_body.is_some() || go_models.is_some() || nous_models.is_some();

    let live_catalog = live_body
        .and_then(|body| validate_live_catalog(oc_llm::catalog::refresh::parse_live_owned(body)));
    let had_payloads = live_catalog.is_some() || go_models.is_some() || nous_models.is_some();
    if !had_raw_payloads && !live_ok && credentials.is_empty() && config.is_none() {
        rt.shutdown_timeout(std::time::Duration::from_millis(200));
        return RefreshOutcome {
            published: false,
            conditional,
        };
    }

    let mut next = if let Some(live) = live_catalog {
        let Ok(mut assembled) =
            oc_llm::registry::CatalogPipeline::new(oc_llm::registry::builtin_registry())
                .with_base(live)
                .with_builtins(true)
                .build()
        else {
            rt.shutdown_timeout(std::time::Duration::from_millis(200));
            return RefreshOutcome {
                published: false,
                conditional,
            };
        };
        if go_models.is_none() {
            apply_cached_opencode_go_models(&mut assembled);
        }
        if nous_models.is_none() {
            apply_cached_nous_models(&mut assembled);
        }
        tracing::info!("model catalog refreshed from {models_url}");
        assembled
    } else {
        cell.current().as_ref().clone()
    };

    if let Some(models) = go_models {
        let (upserted, removed) = oc_llm::catalog::refresh::apply_provider_models(
            &mut next,
            oc_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
            models,
        );
        tracing::info!(upserted, removed, "opencode-go model list refreshed");
    }
    if let Some(models) = nous_models {
        next.upsert_provider(oc_llm::catalog::refresh::default_nous_provider());
        next.upsert_provider_models(models);
    }

    // Generic provider discovery hits every connected provider's `/models`, so
    // fast conditional polls only run it when the published catalog changed;
    // the periodic full refresh covers provider-side-only changes.
    let run_discovery = force_full || catalog_changed;
    let reports = if run_discovery {
        rt.block_on(oc_server::data::model::apply_discovery_targets(
            &mut next,
            credentials,
            config,
            false,
        ))
    } else {
        Vec::new()
    };
    rt.shutdown_timeout(std::time::Duration::from_millis(200));

    let discovered = reports.iter().any(|report| report.added > 0);
    for report in &reports {
        tracing::debug!(
            provider = %report.provider_id,
            added = report.added,
            skipped_existing = report.skipped_existing,
            error = report.error.as_deref().unwrap_or(""),
            "provider model discovery"
        );
    }
    if !(had_payloads || discovered || (force_full && live_ok)) {
        return RefreshOutcome {
            published: false,
            conditional,
        };
    }

    if let Some(config) = config
        && let Some(providers) = config.merged().get("providers")
        && let Err(error) = next.apply_config(providers)
    {
        tracing::warn!(%error, "catalog config reapply failed");
        return RefreshOutcome {
            published: false,
            conditional,
        };
    }
    if let Some(antigravity) = antigravity {
        antigravity.overlay_catalog(&mut next);
    }
    if let Some(antigravity_acp) = antigravity_acp {
        antigravity_acp.overlay_catalog(&mut next);
    }
    next.shrink_to_fit();
    let previous = cell.swap(next);
    drop(previous);
    RefreshOutcome {
        published: true,
        conditional,
    }
}

async fn refresh_catalog_once(
    cell: &Arc<oc_llm::CatalogCell>,
    state: &AppState,
    force_full: bool,
) -> RefreshOutcome {
    let models_url = oc_llm::catalog::refresh::models_url();
    let credentials = match state.store() {
        Some(store) => store.list_credentials().await.unwrap_or_else(|error| {
            tracing::debug!(%error, "credentials unavailable for provider discovery");
            Vec::new()
        }),
        None => Vec::new(),
    };
    let config = state.config().cloned();
    let antigravity = state.antigravity().cloned();
    let antigravity_acp = state.antigravity_acp().cloned();
    let cell_for_thread = Arc::clone(cell);

    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let Ok(handle) = std::thread::Builder::new()
        .name("catalog-refresh".to_owned())
        .spawn(move || {
            struct DoneNotify(Option<tokio::sync::oneshot::Sender<()>>);
            impl Drop for DoneNotify {
                fn drop(&mut self) {
                    if let Some(tx) = self.0.take() {
                        let _ = tx.send(());
                    }
                }
            }
            let _notify = DoneNotify(Some(done_tx));
            run_catalog_refresh_sync(
                &cell_for_thread,
                &models_url,
                &credentials,
                config.as_deref(),
                antigravity.as_deref(),
                antigravity_acp.as_deref(),
                force_full,
            )
        })
    else {
        return RefreshOutcome::default();
    };

    let _ = done_rx.await;
    while !handle.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let outcome = handle.join().ok().unwrap_or_default();
    oc_alloc::purge_idle_memory();
    if outcome.published {
        state.publish(oc_types::EventEnvelope::now(
            "models-dev.refreshed",
            serde_json::json!({}),
        ));
    }
    outcome
}
