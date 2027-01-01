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
    pub(crate) external_agents: Arc<escape_antigravity::acp::ExternalAgentHub>,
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
    let external_agents = Arc::new(build_external_agent_hub(
        directory,
        Arc::clone(&antigravity_acp),
    ));

    let catalog = std::sync::Arc::new(escape_llm::CatalogCell::new(catalog));
    Ok(Services {
        store,
        config,
        catalog,
        antigravity,
        antigravity_acp,
        external_agents,
    })
}

fn build_external_agent_hub(
    directory: &std::path::Path,
    antigravity_acp: Arc<escape_antigravity::acp::AntigravityAcpManager>,
) -> escape_antigravity::acp::ExternalAgentHub {
    use escape_antigravity::acp::{
        AntigravityDriver, CodexAppServerDriver, ExternalAgentHub, ExternalAgentLifecycleManager,
        GenericAcpConfig, GenericAcpDriver, builtin_external_agents,
    };
    let state_dir = crate::paths::default_db_path()
        .parent()
        .map_or_else(|| directory.to_path_buf(), std::path::Path::to_path_buf);
    let lifecycle = Arc::new(ExternalAgentLifecycleManager::new(state_dir.join("agents")));
    let hub = ExternalAgentHub::new();
    hub.set_lifecycle(Arc::clone(&lifecycle));
    hub.register(Arc::new(AntigravityDriver::new(antigravity_acp)));
    let mcp_bridge_exe = std::env::current_exe().ok();
    for descriptor in builtin_external_agents() {
        if descriptor.id == escape_types::ANTIGRAVITY_ACP_PROVIDER_ID {
            continue;
        }
        if descriptor.protocol == escape_types::ExternalAgentProtocol::CodexAppServer {
            hub.register(Arc::new(
                CodexAppServerDriver::new(None).with_lifecycle(Arc::clone(&lifecycle)),
            ));
            continue;
        }
        let cfg = GenericAcpConfig {
            lifecycle: Some(Arc::clone(&lifecycle)),
            mcp_bridge_exe: mcp_bridge_exe.clone(),
            ..GenericAcpConfig::default()
        };
        hub.register(Arc::new(GenericAcpDriver::new(descriptor, cfg)));
    }
    hub
}

async fn load_initial_catalog_isolated(
    config: Arc<escape_config::ConfigService>,
) -> anyhow::Result<escape_llm::Catalog> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("catalog-init".to_owned())
        .spawn(move || {
            let _ = tx.send(load_base_catalog_sync());
        })
        .context("spawn initial catalog loader")?;
    let mut catalog = rx
        .await
        .map_err(|_| anyhow::anyhow!("initial catalog loader panicked"))??;
    escape_llm::catalog::gc_interned_strings();
    escape_alloc::purge_idle_memory();

    let reports = escape_server::data::model::apply_discovery_targets(
        &mut catalog,
        &[],
        Some(config.as_ref()),
        true,
    )
    .await;
    for report in &reports {
        tracing::debug!(
            provider = %report.provider_id,
            added = report.added,
            skipped_existing = report.skipped_existing,
            error = report.error.as_deref().unwrap_or(""),
            "provider model discovery (cached)"
        );
    }

    if let Some(providers) = config.merged().get("providers") {
        catalog
            .apply_config(providers)
            .context("apply providers over discovered models")?;
    }
    catalog.shrink_to_fit();
    Ok(catalog)
}

fn load_base_catalog_sync() -> anyhow::Result<escape_llm::Catalog> {
    let cache_path = escape_llm::catalog::refresh::cache_path();
    let cached_live = if cache_path.is_file() {
        match escape_llm::catalog::refresh::parse_live_cache(&cache_path) {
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
        }
    } else {
        None
    };

    let base = match cached_live {
        Some(live) => live,
        // Parse the embedded snapshot into the process catalog directly.
        // `embedded_cached` keeps a second parsed copy in a process-wide cache,
        // and that duplicate is enough to push idle RSS over the 60 MB budget.
        None => {
            escape_llm::Catalog::from_embedded_snapshot().context("load embedded model catalog")?
        }
    };
    let mut catalog =
        escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
            .with_base(base)
            .with_builtins(true)
            .build()
            .context("build model catalog pipeline")?;
    apply_cached_nous_models(&mut catalog);
    apply_cached_opencode_go_models(&mut catalog);
    Ok(catalog)
}

#[cfg(test)]
pub(super) fn load_initial_catalog_sync(
    config: &escape_config::ConfigService,
) -> anyhow::Result<escape_llm::Catalog> {
    let mut catalog = load_base_catalog_sync()?;
    if let Some(providers) = config.merged().get("providers") {
        catalog
            .apply_config(providers)
            .context("apply providers over discovered models")?;
    }
    catalog.shrink_to_fit();
    Ok(catalog)
}
