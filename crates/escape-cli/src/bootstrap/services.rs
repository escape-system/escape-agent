//! Service bootstrap: store, configuration, catalog and Antigravity wiring.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;

use super::catalog::{
    apply_cached_nous_models, apply_cached_opencode_go_models, open_legacy_antigravity,
};
use crate::paths::default_db_path;

pub(crate) struct Services {
    pub(crate) store: std::sync::Arc<escape_store::Store>,
    pub(crate) config: std::sync::Arc<escape_config::ConfigService>,
    pub(crate) catalog: std::sync::Arc<escape_llm::CatalogCell>,
    pub(crate) antigravity: Option<Arc<escape_antigravity::AntigravityService>>,
    pub(crate) antigravity_acp: Arc<escape_antigravity::acp::AntigravityAcpManager>,
}

/// Open the SQLite store with the legacy checksum-mismatch fallback.
pub(crate) async fn open_store(db: Option<PathBuf>) -> anyhow::Result<Arc<escape_store::Store>> {
    let explicit_db = db.is_some();
    let db_path = db.unwrap_or_else(default_db_path);
    match escape_store::Store::open(&db_path).await {
        Ok(store) => Ok(Arc::new(store)),
        Err(error) if !explicit_db && error.to_string().contains("checksum") => {
            let fallback = db_path.with_file_name("opencode-rust.db");
            tracing::warn!(
                primary = %db_path.display(),
                fallback = %fallback.display(),
                "default database has an incompatible migration table; using opencode-rust.db"
            );
            Ok(Arc::new(
                escape_store::Store::open(&fallback)
                    .await
                    .with_context(|| format!("open database {}", fallback.display()))?,
            ))
        }
        Err(error) => Err(error).with_context(|| format!("open database {}", db_path.display())),
    }
}

pub(crate) async fn open_services(
    directory: &std::path::Path,
    db: Option<PathBuf>,
) -> anyhow::Result<Services> {
    let store = open_store(db).await?;
    let config = std::sync::Arc::new(
        escape_config::ConfigService::load(escape_config::LoadOptions {
            directory: directory.to_path_buf(),
            env: std::env::vars().collect(),
        })
        .context("load configuration")?,
    );
    let config_for_init = Arc::clone(&config);
    let mut catalog = load_initial_catalog_isolated(config_for_init).await?;
    let antigravity =
        open_legacy_antigravity(&store, &mut catalog, config.as_ref(), directory).await;
    let antigravity_acp = Arc::new(crate::antigravity_cmd::acp::build_acp_manager(directory));
    antigravity_acp.overlay_catalog(&mut catalog);

    let catalog = std::sync::Arc::new(escape_llm::CatalogCell::new(catalog));
    escape_alloc::purge_idle_memory();
    Ok(Services {
        store,
        config,
        catalog,
        antigravity,
        antigravity_acp,
    })
}

async fn load_initial_catalog_isolated(
    config: Arc<escape_config::ConfigService>,
) -> anyhow::Result<escape_llm::Catalog> {
    let handle = std::thread::Builder::new()
        .name("catalog-init".to_owned())
        .spawn(move || load_initial_catalog_sync(&config))
        .context("spawn initial catalog loader")?;
    while !handle.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let result = handle
        .join()
        .map_err(|_| anyhow::anyhow!("initial catalog loader panicked"))?;
    escape_alloc::purge_idle_memory();
    result
}

pub(super) fn load_initial_catalog_sync(
    config: &escape_config::ConfigService,
) -> anyhow::Result<escape_llm::Catalog> {
    let cached_live =
        match escape_llm::catalog::refresh::read_cache(&escape_llm::catalog::refresh::cache_path())
        {
            Some(Ok(body)) => match escape_llm::catalog::refresh::parse_live_owned(body) {
                Ok(live) if escape_llm::catalog::refresh::is_plausible(&live) => Some(live),
                Ok(live) => {
                    tracing::warn!(
                        models = live.models().len(),
                        "cached model catalog too small; using the embedded snapshot"
                    );
                    None
                }
                Err(error) => {
                    tracing::warn!(%error, "cached model catalog unparseable");
                    None
                }
            },
            Some(Err(error)) => {
                tracing::warn!(%error, "cached model catalog unreadable");
                None
            }
            None => None,
        };

    let base = match cached_live {
        Some(live) => live,
        None => escape_llm::Catalog::from_snapshot(escape_llm::catalog::EMBEDDED_SNAPSHOT)
            .context("load embedded model catalog")?,
    };
    let mut catalog =
        escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
            .with_base(base)
            .with_builtins(true)
            .build()
            .context("build model catalog pipeline")?;
    apply_cached_nous_models(&mut catalog);
    apply_cached_opencode_go_models(&mut catalog);

    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
    {
        let reports = rt.block_on(escape_server::data::model::apply_discovery_targets(
            &mut catalog,
            &[],
            Some(config),
            true,
        ));
        rt.shutdown_timeout(std::time::Duration::from_millis(50));
        for report in &reports {
            tracing::debug!(
                provider = %report.provider_id,
                added = report.added,
                skipped_existing = report.skipped_existing,
                error = report.error.as_deref().unwrap_or(""),
                "provider model discovery (cached)"
            );
        }
    }

    if let Some(providers) = config.merged().get("providers") {
        catalog
            .apply_config(providers)
            .context("apply providers over discovered models")?;
    }
    catalog.shrink_to_fit();
    Ok(catalog)
}
