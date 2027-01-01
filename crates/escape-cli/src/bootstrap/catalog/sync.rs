use std::time::{Duration, Instant};

use super::fetch::{CatalogPoll, RefreshFetch, fetch_refresh_bodies, validate_live_catalog};
use super::providers::{apply_cached_nous_models, apply_cached_opencode_go_models};

/// Maximum time between generic provider `/v1/models` discovery passes even
/// when `models.dev` keeps answering `304 Not Modified`.
pub(super) const PROVIDER_DISCOVERY_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Returns whether a provider discovery pass is due at `now`.
pub(super) fn is_discovery_due(last_discovery: Option<Instant>, now: Instant) -> bool {
    last_discovery
        .is_none_or(|last| now.saturating_duration_since(last) >= PROVIDER_DISCOVERY_INTERVAL)
}

/// What one refresh pass did, so the loop can pick the next poll interval.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct RefreshOutcome {
    pub(super) published: bool,
    /// `Some(true)` when the catalog endpoint answered with `ETag` support
    /// (`304` or a body carrying an `ETag`), `None` when the check failed.
    pub(super) conditional: Option<bool>,
    /// `true` when generic provider `/v1/models` discovery ran during this pass.
    pub(super) ran_discovery: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_catalog_refresh_sync(
    cell: &escape_llm::CatalogCell,
    models_url: &str,
    credentials: &[serde_json::Value],
    config: Option<&escape_config::ConfigService>,
    antigravity: Option<&escape_antigravity::AntigravityService>,
    antigravity_acp: Option<&escape_antigravity::acp::AntigravityAcpManager>,
    force_full: bool,
    discovery_due: bool,
) -> RefreshOutcome {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
    else {
        return RefreshOutcome::default();
    };

    let fetch = rt.block_on(fetch_refresh_bodies(models_url, force_full));
    let outcome = run_catalog_refresh_with_poll(
        &rt,
        cell,
        models_url,
        fetch,
        credentials,
        config,
        antigravity,
        antigravity_acp,
        force_full,
        discovery_due,
    );
    rt.shutdown_timeout(Duration::from_millis(200));
    outcome
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn run_catalog_refresh_with_poll(
    rt: &tokio::runtime::Runtime,
    cell: &escape_llm::CatalogCell,
    models_url: &str,
    fetch: RefreshFetch,
    credentials: &[serde_json::Value],
    config: Option<&escape_config::ConfigService>,
    antigravity: Option<&escape_antigravity::AntigravityService>,
    antigravity_acp: Option<&escape_antigravity::acp::AntigravityAcpManager>,
    force_full: bool,
    discovery_due: bool,
) -> RefreshOutcome {
    let RefreshFetch {
        catalog,
        opencode_go: go_models,
        nous: nous_models,
        conditional,
    } = fetch;
    let catalog_changed = matches!(
        catalog,
        CatalogPoll::Modified | CatalogPoll::ModifiedBody(_)
    );
    let live_ok = matches!(
        catalog,
        CatalogPoll::Modified | CatalogPoll::ModifiedBody(_) | CatalogPoll::NotModified
    );
    let feed_changed = go_models.is_some() || nous_models.is_some();
    let run_discovery = force_full || catalog_changed || discovery_due;
    // Fast conditional poll: 304, unchanged feeds, and discovery not due mean
    // there is nothing to rebuild, swap or announce.
    if !catalog_changed && !feed_changed && !force_full && !discovery_due {
        return RefreshOutcome {
            published: false,
            conditional,
            ran_discovery: false,
        };
    }
    let live_catalog = match catalog {
        CatalogPoll::Modified => Some(validate_live_catalog(
            escape_llm::catalog::refresh::parse_live_cache(
                &escape_llm::catalog::refresh::cache_path(),
            ),
        ))
        .flatten(),
        CatalogPoll::ModifiedBody(body) => {
            validate_live_catalog(escape_llm::catalog::refresh::parse_live_owned(body))
        }
        CatalogPoll::NotModified | CatalogPoll::Failed => None,
    };
    let had_raw_payloads = catalog_changed || go_models.is_some() || nous_models.is_some();
    let had_payloads = live_catalog.is_some() || go_models.is_some() || nous_models.is_some();
    if !had_raw_payloads && !live_ok && credentials.is_empty() && config.is_none() {
        return RefreshOutcome {
            published: false,
            conditional,
            ran_discovery: false,
        };
    }

    let mut next = if let Some(live) = live_catalog {
        let Ok(mut assembled) =
            escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
                .with_base(live)
                .with_builtins(true)
                .build()
        else {
            return RefreshOutcome {
                published: false,
                conditional,
                ran_discovery: false,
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
        let (upserted, removed) = escape_llm::catalog::refresh::apply_provider_models(
            &mut next,
            escape_llm::catalog::refresh::OPENCODE_GO_PROVIDER_ID,
            models,
        );
        tracing::info!(upserted, removed, "opencode-go model list refreshed");
    }
    if let Some(models) = nous_models {
        next.upsert_provider(escape_llm::catalog::refresh::default_nous_provider());
        next.upsert_provider_models(models);
    }

    // Generic provider discovery runs on full passes, catalog changes, or once
    // `PROVIDER_DISCOVERY_INTERVAL` has elapsed since the previous discovery.
    let reports = if run_discovery {
        rt.block_on(escape_server::data::model::apply_discovery_targets(
            &mut next,
            credentials,
            config,
            false,
        ))
    } else {
        Vec::new()
    };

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
            ran_discovery: run_discovery,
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
            ran_discovery: run_discovery,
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
    escape_llm::catalog::gc_interned_strings();
    RefreshOutcome {
        published: true,
        conditional,
        ran_discovery: run_discovery,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;

    #[test]
    fn discovery_ttl_triggers_after_interval() {
        let start = Instant::now();
        assert!(is_discovery_due(None, start));
        assert!(!is_discovery_due(
            Some(start),
            start + PROVIDER_DISCOVERY_INTERVAL.saturating_sub(Duration::from_secs(1))
        ));
        assert!(is_discovery_due(
            Some(start),
            start + PROVIDER_DISCOVERY_INTERVAL
        ));
    }

    #[test]
    fn conditional_304_skips_fast_poll_when_discovery_not_due() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let catalog =
            escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
                .with_builtins(true)
                .build()
                .unwrap();
        let cell = escape_llm::CatalogCell::new(catalog);
        let outcome = run_catalog_refresh_with_poll(
            &rt,
            &cell,
            "http://127.0.0.1:1/api.json",
            RefreshFetch {
                catalog: CatalogPoll::NotModified,
                opencode_go: None,
                nous: None,
                conditional: Some(true),
            },
            &[],
            None,
            None,
            None,
            false,
            false,
        );
        assert_eq!(
            outcome,
            RefreshOutcome {
                published: false,
                conditional: Some(true),
                ran_discovery: false,
            }
        );
    }

    #[test]
    fn conditional_304_publishes_when_discovery_ttl_finds_new_model() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let base_url = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = Router::new().route(
                "/models",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "data": [{"id": "discovered-ttl-model"}]
                    }))
                }),
            );
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            format!("http://{addr}")
        });

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("escape.json"),
            serde_json::json!({
                "providers": {
                    "local-ttl": {
                        "name": "Local TTL",
                        "api": "openai-completions",
                        "options": {
                            "baseURL": base_url,
                            "apiKey": "dummy-key"
                        },
                        "models": {}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let cfg = escape_config::ConfigService::load(escape_config::LoadOptions::new(dir.path()))
            .unwrap();
        let mut catalog =
            escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
                .with_builtins(true)
                .build()
                .unwrap();
        catalog
            .apply_config(cfg.merged().get("providers").unwrap())
            .unwrap();
        let cell = escape_llm::CatalogCell::new(catalog);

        let outcome = run_catalog_refresh_with_poll(
            &rt,
            &cell,
            "http://127.0.0.1:1/api.json",
            RefreshFetch {
                catalog: CatalogPoll::NotModified,
                opencode_go: None,
                nous: None,
                conditional: Some(true),
            },
            &[],
            Some(&cfg),
            None,
            None,
            false,
            true,
        );
        assert!(outcome.ran_discovery);
        assert!(outcome.published);
        assert_eq!(outcome.conditional, Some(true));
        assert!(
            cell.current()
                .model("local-ttl", "discovered-ttl-model")
                .is_some(),
            "discovered model should be swapped into live catalog even on 304"
        );
    }
}
