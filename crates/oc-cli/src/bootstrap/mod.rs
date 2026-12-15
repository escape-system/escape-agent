//! Server wiring: store/config/catalog, extensions, runtime and background tasks.

mod catalog;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use oc_server::AppState;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::job::{BusJobEvents, StoreJobSource, deliver_restart_wakeups, job_config};
use crate::paths::default_db_path;
use crate::schedule::spawn_schedule_runner;
use crate::scribe;
use crate::service;
use catalog::{
    apply_cached_nous_models, apply_cached_opencode_go_models, configure_provider_rate_limits,
    open_legacy_antigravity, spawn_catalog_refresh_loop,
};

#[cfg(test)]
pub(crate) use catalog::antigravity_legacy_oauth_enabled;

/// Stop everything spawned for the server, in dependency order.
pub(crate) async fn shutdown_services(
    schedule_runner: Option<JoinHandle<()>>,
    lsp: &oc_lsp::LspSupervisor,
    extensions: &Extensions,
    runtime: &oc_runtime::Runtime,
    pty: &oc_pty::PtyManager,
    broker: &oc_server::PermissionBroker,
) {
    if let Some(handle) = schedule_runner {
        handle.abort();
        let _ = handle.await;
    }
    if let Some(handle) = &extensions.acp_bridge {
        handle.abort();
    }
    extensions.antigravity_acp.shutdown().await;
    if let Some(path) = &extensions.mcp_bridge_file {
        let _ = std::fs::remove_file(path);
    }
    lsp.shutdown_all().await;
    extensions.jobs.shutdown().await;
    runtime.shutdown().await;
    pty.shutdown();
    broker.reject_all("The server is shutting down.");
}

pub(crate) struct Services {
    pub(crate) store: std::sync::Arc<oc_store::Store>,
    pub(crate) config: std::sync::Arc<oc_config::ConfigService>,
    pub(crate) catalog: std::sync::Arc<oc_llm::CatalogCell>,
    pub(crate) antigravity: Option<Arc<oc_antigravity::AntigravityService>>,
    pub(crate) antigravity_acp: Arc<oc_antigravity::acp::AntigravityAcpManager>,
}

/// Open the SQLite store with the legacy checksum-mismatch fallback.
pub(crate) async fn open_store(db: Option<PathBuf>) -> anyhow::Result<Arc<oc_store::Store>> {
    let explicit_db = db.is_some();
    let db_path = db.unwrap_or_else(default_db_path);
    match oc_store::Store::open(&db_path).await {
        Ok(store) => Ok(Arc::new(store)),
        Err(error) if !explicit_db && error.to_string().contains("checksum") => {
            let fallback = db_path.with_file_name("opencode-rust.db");
            tracing::warn!(
                primary = %db_path.display(),
                fallback = %fallback.display(),
                "default database has an incompatible migration table; using opencode-rust.db"
            );
            Ok(Arc::new(
                oc_store::Store::open(&fallback)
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
        oc_config::ConfigService::load(oc_config::LoadOptions {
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

    let catalog = std::sync::Arc::new(oc_llm::CatalogCell::new(catalog));
    oc_alloc::purge_idle_memory();
    Ok(Services {
        store,
        config,
        catalog,
        antigravity,
        antigravity_acp,
    })
}

async fn load_initial_catalog_isolated(
    config: Arc<oc_config::ConfigService>,
) -> anyhow::Result<oc_llm::Catalog> {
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
    oc_alloc::purge_idle_memory();
    result
}

fn load_initial_catalog_sync(config: &oc_config::ConfigService) -> anyhow::Result<oc_llm::Catalog> {
    let cached_live =
        match oc_llm::catalog::refresh::read_cache(&oc_llm::catalog::refresh::cache_path()) {
            Some(Ok(body)) => match oc_llm::catalog::refresh::parse_live_owned(body) {
                Ok(live) if oc_llm::catalog::refresh::is_plausible(&live) => Some(live),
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
        None => oc_llm::Catalog::from_snapshot(oc_llm::catalog::EMBEDDED_SNAPSHOT)
            .context("load embedded model catalog")?,
    };
    let mut catalog = oc_llm::registry::CatalogPipeline::new(oc_llm::registry::builtin_registry())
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
        let reports = rt.block_on(oc_server::data::model::apply_discovery_targets(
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

pub(crate) struct Extensions {
    pub(crate) lsp: Arc<oc_lsp::LspSupervisor>,
    pub(crate) jobs: Arc<oc_jobs::JobService>,
    pub(crate) job_events: BusJobEvents,
    pub(crate) antigravity_acp: Arc<oc_antigravity::acp::AntigravityAcpManager>,
    pub(crate) acp_bridge: Option<JoinHandle<()>>,
    pub(crate) mcp_bridge_file: Option<PathBuf>,
    pub(crate) providers: Vec<Arc<dyn oc_runtime::ToolProvider>>,
}

pub(crate) async fn attach_runtime(
    state: AppState,
    services: &Services,
    extensions: &Extensions,
) -> anyhow::Result<(
    AppState,
    Arc<oc_runtime::Runtime>,
    Arc<oc_server::PermissionBroker>,
)> {
    let broker = Arc::new(oc_server::PermissionBroker::from_state(&state));
    let raw_client = oc_llm::LlmClient::new()
        .context("create provider client")?
        .with_retry_policy(oc_llm::RetryPolicy::single_attempt());
    configure_provider_rate_limits(&raw_client, services.config.as_ref());
    let client = Arc::new(oc_llm::SharedLlmClient::new(raw_client));
    if let Some(antigravity) = services.antigravity.clone() {
        let hook: Arc<dyn oc_llm::LlmTransportHook> = antigravity;
        client.set_hook(Some(hook));
    }
    let mut runtime = oc_runtime::Runtime::new(oc_runtime::RuntimeConfig {
        store: services.store.clone(),
        config: services.config.clone(),
        catalog: services.catalog.clone(),
        client: Arc::clone(&client),
        tools: Arc::new(oc_tools::ToolRegistry::with_defaults()),
        sink: Arc::new(oc_server::BusSink::from_state(&state)),
        permissions: broker.clone(),
    });
    runtime = runtime
        .with_harness_turn(Arc::new(
            oc_server::data::antigravity_acp::AntigravityAcpTurnHook::new(Arc::clone(
                &extensions.antigravity_acp,
            )),
        ))
        .with_jobs(Arc::clone(&extensions.jobs))
        .with_edit_diagnostics(Arc::new(
            oc_server::data::lsp_tools::LspEditDiagnosticsHook::new(Arc::clone(&extensions.lsp)),
        ))
        .with_semantic_oracle(Arc::new(
            oc_server::data::lsp_tools::LspSemanticOracle::new(Arc::clone(&extensions.lsp)),
        ));
    for provider in &extensions.providers {
        runtime.add_tool_provider(Arc::clone(provider));
    }
    let catalog_generation = services.catalog.current();
    if let Some(scribe) = scribe::attach(
        services.config.as_ref(),
        catalog_generation.as_ref(),
        Arc::clone(&client),
        Arc::clone(&services.store),
    ) {
        runtime = runtime.with_scribe(Arc::new(scribe));
    }
    let mut observer_engine = None;
    if let Some(handle) = oc_server::observer_host::build_for_state(
        &state,
        Arc::clone(&services.store),
        services.config.as_ref(),
        catalog_generation.as_ref(),
        Arc::clone(&client),
    ) {
        let engine = Arc::clone(&handle.engine);
        observer_engine = Some(engine);
        runtime = runtime.with_observer(oc_runtime::ObserverBinding {
            engine: handle.engine,
            goals: handle.goals,
            repairs: handle.repairs,
        });
    }
    let runtime = Arc::new(runtime);
    extensions.job_events.set_runtime(&runtime);
    runtime.start().await.context("start runtime")?;
    let mut state = state
        .with_runtime(runtime.clone())
        .with_permissions(broker.clone())
        .with_llm(Arc::clone(&client));
    deliver_restart_wakeups(&state, &extensions.jobs).await;
    if let Some(engine) = observer_engine {
        state = state.with_observer_engine(engine);
    }
    Ok((state, runtime, broker))
}

/// Builds the MCP/LSP/plugin/lane extensions and attaches them to the state.
pub(crate) async fn attach_extensions(
    mut state: AppState,
    services: &Services,
    directory: &std::path::Path,
) -> anyhow::Result<(AppState, Extensions)> {
    let mut providers: Vec<Arc<dyn oc_runtime::ToolProvider>> = Vec::new();

    match oc_server::data::mcp::McpManager::from_config(services.config.as_ref(), directory) {
        Ok(manager) => {
            state = state.with_mcp(Arc::new(manager));
        }
        Err(error) => {
            tracing::warn!(%error, "MCP servers unavailable");
        }
    }
    if let Some(manager) = state.mcp().cloned() {
        let provider: Arc<dyn oc_runtime::ToolProvider> =
            Arc::new(oc_server::data::mcp_tools::McpToolProvider::new(manager));
        providers.push(provider);
    }

    let lsp = Arc::new(oc_lsp::LspSupervisor::new(
        oc_lsp::LspConfig::from_config(services.config.merged()),
        directory.to_path_buf(),
    ));
    state = state.with_lsp(Arc::clone(&lsp));
    if let Some(supervisor) = state.lsp().cloned() {
        let provider: Arc<dyn oc_runtime::ToolProvider> =
            Arc::new(oc_server::data::lsp_tools::LspToolProvider::new(supervisor));
        providers.push(provider);
    }

    if let Some(antigravity) = services.antigravity.clone() {
        antigravity.spawn_background_version_check();
        antigravity.spawn_background_maintenance();
        state = state.with_antigravity(Arc::clone(&antigravity));
        let provider: Arc<dyn oc_runtime::ToolProvider> =
            Arc::new(oc_server::data::antigravity_tools::AntigravityToolProvider::new(antigravity));
        providers.push(provider);
    }

    state = state.with_antigravity_acp(Arc::clone(&services.antigravity_acp));
    let acp_bridge = oc_server::data::antigravity_acp::spawn_bus_bridge(&state);

    state = state.with_plugins(Arc::new(oc_plugin::PluginRegistry::new()));

    let pruned = oc_runtime::cleanup_stale_job_logs(std::time::Duration::from_secs(24 * 3600));
    if pruned > 0 {
        tracing::debug!(removed = pruned, "cleaned stale job log files");
    }

    let runner = Arc::new(oc_runtime::ProcessJobRunner::unbound());
    runner.bind_context(Arc::clone(&services.config), Arc::clone(&services.store));
    let job_events = BusJobEvents::new(
        state.bus().clone(),
        directory.to_string_lossy().into_owned(),
        Some(Arc::clone(&services.store)),
    );
    let events: Arc<dyn oc_jobs::JobEvents> = Arc::new(job_events.clone());
    let runner_handle: Arc<dyn oc_jobs::JobRunner> = runner.clone();
    let clock: Arc<dyn oc_jobs::Clock> = Arc::new(oc_jobs::SystemClock);
    let jobs = Arc::new(
        oc_jobs::JobService::restore(
            job_config(services.config.as_ref()),
            runner_handle,
            events,
            clock,
            Arc::new(StoreJobSource::new(Arc::clone(&services.store))),
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "job conveyor restore failed");
            anyhow::Error::new(error)
        })
        .context("restore job service")?,
    );
    runner.bind(jobs.as_ref());
    if let Ok(cleaned) = services.store.delete_terminal_jobs(None).await
        && cleaned > 0
    {
        tracing::debug!(removed = cleaned, "cleaned finished job history");
    }
    state = state.with_jobs(Arc::clone(&jobs));

    Ok((
        state,
        Extensions {
            lsp,
            jobs,
            job_events,
            antigravity_acp: Arc::clone(&services.antigravity_acp),
            acp_bridge,
            mcp_bridge_file: None,
            providers,
        },
    ))
}

/// Persists a private (`0600`) ACP MCP bridge descriptor pointing back at the
/// running `opencode serve` listener so `agy acp`'s spawned `opencode mcp`
/// helpers can invoke runtime orchestration tools (`subagent`, `roster`, etc.).
pub(crate) fn attach_acp_mcp_bridge(
    state: &AppState,
    antigravity_acp: &oc_antigravity::acp::AntigravityAcpManager,
) -> Option<PathBuf> {
    let port = state.port();
    if port == 0 {
        return None;
    }
    let state_dir = default_db_path().parent().map_or_else(
        || state.directory().to_path_buf(),
        std::path::Path::to_path_buf,
    );
    if let Err(error) = std::fs::create_dir_all(&state_dir) {
        tracing::warn!(%error, dir = %state_dir.display(), "create MCP bridge dir");
        return None;
    }
    let bridge_path = state_dir.join(format!("acp-mcp-bridge-{}.json", std::process::id()));
    let url = format!("http://127.0.0.1:{port}");
    let token = state.mcp_bridge_token().to_owned();
    let payload = serde_json::json!({
        "url": url,
        "token": token,
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return None;
    };
    if let Err(error) = write_private_file(&bridge_path, &bytes) {
        tracing::warn!(%error, path = %bridge_path.display(), "write ACP MCP bridge file");
        return None;
    }
    antigravity_acp.set_mcp_bridge(oc_antigravity::acp::AcpMcpBridgeTarget {
        bridge_file: Some(bridge_path.clone()),
        server_url: Some(url),
        bearer_token: Some(token),
    });
    Some(bridge_path)
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp-bridge"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let _ = std::fs::remove_file(&tmp_path);

    let write_res: std::io::Result<()> = {
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp_path, bytes)
        }
    };
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Spawn the ctrl-c watcher, the managed-service registration watcher and the
/// schedule runner. Returns the runner handle so shutdown can abort it.
pub(crate) fn start_background_tasks(
    state: &AppState,
    shutdown: &CancellationToken,
    registration: Option<(&std::path::Path, &str)>,
) -> Option<JoinHandle<()>> {
    let signal = shutdown.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutdown requested");
        signal.cancel();
    });
    if let Some((path, id)) = registration {
        let shutdown = shutdown.clone();
        let path = path.to_path_buf();
        let id = id.to_owned();
        tokio::spawn(async move { service::watch(path, id, shutdown).await });
    }
    if let Some(cell) = state.catalog_cell() {
        spawn_catalog_refresh_loop(std::sync::Arc::clone(cell), state.clone(), shutdown.clone());
    }
    spawn_schedule_runner(state.clone(), shutdown.clone())
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut sigterm) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
