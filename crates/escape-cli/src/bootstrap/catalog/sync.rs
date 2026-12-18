use super::fetch::{CatalogPoll, RefreshFetch, fetch_refresh_bodies, validate_live_catalog};
use super::providers::{apply_cached_nous_models, apply_cached_opencode_go_models};

/// What one refresh pass did, so the loop can pick the next poll interval.
#[derive(Clone, Copy, Default)]
pub(super) struct RefreshOutcome {
    pub(super) published: bool,
    /// `Some(true)` when the catalog endpoint answered with `ETag` support
    /// (`304` or a body carrying an `ETag`), `None` when the check failed.
    pub(super) conditional: Option<bool>,
}

#[allow(clippy::too_many_lines)]
pub(super) fn run_catalog_refresh_sync(
    cell: &escape_llm::CatalogCell,
    models_url: &str,
    credentials: &[serde_json::Value],
    config: Option<&escape_config::ConfigService>,
    antigravity: Option<&escape_antigravity::AntigravityService>,
    antigravity_acp: Option<&escape_antigravity::acp::AntigravityAcpManager>,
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

    let live_catalog = live_body.and_then(|body| {
        validate_live_catalog(escape_llm::catalog::refresh::parse_live_owned(body))
    });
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
            escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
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

    // Generic provider discovery hits every connected provider's `/models`, so
    // fast conditional polls only run it when the published catalog changed;
    // the periodic full refresh covers provider-side-only changes.
    let run_discovery = force_full || catalog_changed;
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
