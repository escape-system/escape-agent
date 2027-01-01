pub(super) fn validate_live_catalog(
    parsed: Result<escape_llm::Catalog, escape_llm::LlmError>,
) -> Option<escape_llm::Catalog> {
    match parsed {
        Ok(live) if escape_llm::catalog::refresh::is_plausible(&live) => Some(live),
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
pub(super) enum CatalogPoll {
    /// A fresh body was received and written to the on-disk cache.
    Modified,
    /// Cache write failed; keep the body so the refresh can still parse it.
    ModifiedBody(String),
    /// Upstream answered `304 Not Modified`; the cached body stays current.
    NotModified,
    /// Fetch, parse or HTTP status failed; keep serving the current catalog.
    Failed,
}

pub(super) struct RefreshFetch {
    pub(super) catalog: CatalogPoll,
    pub(super) opencode_go: Option<Vec<escape_llm::ModelInfo>>,
    pub(super) nous: Option<Vec<escape_llm::ModelInfo>>,
    pub(super) conditional: Option<bool>,
}

pub(super) async fn fetch_refresh_bodies(models_url: &str, force_full: bool) -> RefreshFetch {
    let models_cache = escape_llm::catalog::refresh::cache_path();
    let client = escape_llm::catalog::refresh::transient_client();
    // Only send `If-None-Match` while a cached body exists: a `304` is useful
    // only when there is a matching body to keep serving.
    let cached_body = matches!(
        escape_llm::catalog::refresh::read_cache(&models_cache),
        Some(Ok(_))
    );
    let cached_etag = cached_body
        .then(|| escape_llm::catalog::refresh::read_cache_etag(&models_cache))
        .flatten();
    let (catalog, conditional) = match escape_llm::catalog::refresh::fetch_live_conditional(
        &client,
        models_url,
        cached_etag.as_deref(),
    )
    .await
    {
        Ok(escape_llm::catalog::refresh::LiveFetch::NotModified) => {
            (CatalogPoll::NotModified, Some(true))
        }
        Ok(escape_llm::catalog::refresh::LiveFetch::Modified { body, etag }) => {
            let cached = match escape_llm::catalog::refresh::write_cache(&models_cache, &body) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "model catalog cache write failed");
                    false
                }
            };
            let supported = etag.is_some();
            if let Err(error) =
                escape_llm::catalog::refresh::write_cache_etag(&models_cache, etag.as_deref())
            {
                tracing::debug!(%error, "model catalog etag cache write failed");
            }
            // Drop the 14 MB body as soon as the cache holds it. The refresh
            // then parses the file, so the raw JSON does not sit beside the
            // old and new catalogs.
            let poll = if cached {
                drop(body);
                CatalogPoll::Modified
            } else {
                CatalogPoll::ModifiedBody(body)
            };
            (poll, Some(supported))
        }
        Err(error) => {
            tracing::debug!(%error, "model catalog refresh failed");
            (CatalogPoll::Failed, None)
        }
    };

    let go_url = escape_llm::catalog::refresh::opencode_go_models_url();
    let go_cache = escape_llm::catalog::refresh::opencode_go_cache_path();
    let opencode_go =
        match escape_llm::catalog::refresh::fetch_opencode_go_models_with_body(&client, &go_url)
            .await
        {
            Ok((body, models)) => {
                let unchanged = matches!(
                    escape_llm::catalog::refresh::read_cache(&go_cache),
                    Some(Ok(previous)) if previous == body
                );
                if unchanged {
                    None
                } else {
                    if let Err(error) = escape_llm::catalog::refresh::write_cache(&go_cache, &body)
                    {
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
    let fetch_nous = force_full
        || matches!(
            catalog,
            CatalogPoll::Modified | CatalogPoll::ModifiedBody(_)
        );
    let nous = if fetch_nous {
        let nous_cache = escape_llm::catalog::refresh::nous_cache_path();
        match escape_llm::catalog::refresh::fetch_nous_models_now(&client).await {
            Ok((body, models)) => {
                let unchanged = matches!(
                    escape_llm::catalog::refresh::read_cache(&nous_cache),
                    Some(Ok(previous)) if previous == body
                );
                if unchanged {
                    None
                } else {
                    if let Err(error) =
                        escape_llm::catalog::refresh::write_cache(&nous_cache, &body)
                    {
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
