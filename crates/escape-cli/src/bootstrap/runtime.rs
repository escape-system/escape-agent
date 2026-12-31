//! Runtime and extension attachment for the CLI server.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use escape_server::AppState;
use tokio::task::JoinHandle;

use super::catalog::configure_provider_rate_limits;
use super::services::Services;
use crate::job::{BusJobEvents, StoreJobSource, deliver_restart_wakeups, job_config};
use crate::scribe;

pub(crate) struct Extensions {
    pub(crate) lsp: Arc<escape_lsp::LspSupervisor>,
    pub(crate) jobs: Arc<escape_jobs::JobService>,
    pub(crate) job_events: BusJobEvents,
    pub(crate) antigravity_acp: Arc<escape_antigravity::acp::AntigravityAcpManager>,
    pub(crate) acp_bridge: Option<JoinHandle<()>>,
    pub(crate) mcp_bridge_file: Option<PathBuf>,
    pub(crate) providers: Vec<Arc<dyn escape_runtime::ToolProvider>>,
}

pub(crate) async fn attach_runtime(
    state: AppState,
    services: &Services,
    extensions: &Extensions,
) -> anyhow::Result<(
    AppState,
    Arc<escape_runtime::Runtime>,
    Arc<escape_server::PermissionBroker>,
)> {
    let broker = Arc::new(escape_server::PermissionBroker::from_state(&state));
    let raw_client = escape_llm::LlmClient::new()
        .context("create provider client")?
        .with_retry_policy(escape_llm::RetryPolicy::single_attempt());
    configure_provider_rate_limits(&raw_client, services.config.as_ref());
    let client = Arc::new(escape_llm::SharedLlmClient::new(raw_client));
    if let Some(antigravity) = services.antigravity.clone() {
        let hook: Arc<dyn escape_llm::LlmTransportHook> = antigravity;
        client.set_hook(Some(hook));
    }
    let bus_sink: Arc<dyn escape_runtime::EventSink> =
        Arc::new(escape_server::BusSink::from_state(&state));
    let mut runtime = escape_runtime::Runtime::new(escape_runtime::RuntimeConfig {
        store: services.store.clone(),
        config: services.config.clone(),
        catalog: services.catalog.clone(),
        client: Arc::clone(&client),
        tools: Arc::new(escape_tools::ToolRegistry::with_defaults()),
        sink: Arc::clone(&bus_sink),
        permissions: broker.clone(),
    });
    runtime = runtime
        .with_jobs(Arc::clone(&extensions.jobs))
        .with_edit_diagnostics(Arc::new(
            escape_server::data::lsp_tools::LspEditDiagnosticsHook::new(Arc::clone(
                &extensions.lsp,
            )),
        ))
        .with_semantic_oracle(Arc::new(
            escape_server::data::lsp_tools::LspSemanticOracle::new(Arc::clone(&extensions.lsp)),
        ));
    // Register every external runtime agent driver through the single unified hook layer.
    for driver in services.external_agents.all() {
        runtime.register_harness_turn_hook(Arc::new(
            escape_server::data::external_agents::UnifiedHarnessTurnHook::new(driver),
        ));
    }
    if let Some(plugins) = state.plugins().cloned() {
        runtime = runtime.with_plugin_hooks(Arc::new(
            escape_server::data::plugin::PluginRegistryHookSink::new(plugins),
        ));
    }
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
    if let Some(handle) = escape_server::observer_host::build_for_state_with_key_pool(
        &state,
        Arc::clone(&services.store),
        services.config.as_ref(),
        catalog_generation.as_ref(),
        Arc::clone(&client),
        Some(Arc::clone(runtime.key_pool())),
    ) {
        let engine = Arc::clone(&handle.engine);
        observer_engine = Some(engine);
        runtime = runtime.with_observer(escape_runtime::ObserverBinding {
            engine: handle.engine,
            goals: handle.goals,
            repairs: handle.repairs,
        });
    }
    let runtime = Arc::new(runtime);
    let automations = Arc::new(
        escape_runtime::AutomationService::new(
            services.store.as_ref().clone(),
            Arc::clone(&services.config),
            runtime.as_ref().clone(),
        )
        .with_jobs(Arc::clone(&extensions.jobs))
        .with_sink(bus_sink),
    );
    runtime.set_automations(Arc::clone(&automations));
    extensions.job_events.set_runtime(&runtime);
    runtime.start().await.context("start runtime")?;
    let mut state = state
        .with_runtime(runtime.clone())
        .with_permissions(broker.clone())
        .with_llm(Arc::clone(&client));
    state.set_automations(automations);
    deliver_restart_wakeups(&state, &extensions.jobs).await;
    if let Some(engine) = observer_engine {
        state = state.with_observer_engine(engine);
    }
    Ok((state, runtime, broker))
}

/// Builds the MCP/LSP/plugin/lane extensions and attaches them to the state.
#[allow(clippy::too_many_lines)]
pub(crate) async fn attach_extensions(
    mut state: AppState,
    services: &Services,
    directory: &std::path::Path,
) -> anyhow::Result<(AppState, Extensions)> {
    let mut providers: Vec<Arc<dyn escape_runtime::ToolProvider>> = Vec::new();

    match escape_server::data::mcp::McpManager::from_config(services.config.as_ref(), directory) {
        Ok(manager) => {
            state = state.with_mcp(Arc::new(manager));
        }
        Err(error) => {
            tracing::warn!(%error, "MCP servers unavailable");
        }
    }
    if let Some(manager) = state.mcp().cloned() {
        let provider: Arc<dyn escape_runtime::ToolProvider> = Arc::new(
            escape_server::data::mcp_tools::McpToolProvider::new(manager),
        );
        providers.push(provider);
    }

    let lsp = Arc::new(escape_lsp::LspSupervisor::new(
        escape_lsp::LspConfig::from_config(&services.config.merged()),
        directory.to_path_buf(),
    ));
    state = state.with_lsp(Arc::clone(&lsp));
    if let Some(supervisor) = state.lsp().cloned() {
        let provider: Arc<dyn escape_runtime::ToolProvider> = Arc::new(
            escape_server::data::lsp_tools::LspToolProvider::new(supervisor),
        );
        providers.push(provider);
    }

    if let Some(antigravity) = services.antigravity.clone() {
        antigravity.spawn_background_version_check();
        antigravity.spawn_background_maintenance();
        state = state.with_antigravity(Arc::clone(&antigravity));
        let provider: Arc<dyn escape_runtime::ToolProvider> = Arc::new(
            escape_server::data::antigravity_tools::AntigravityToolProvider::new(antigravity),
        );
        providers.push(provider);
    }

    state = state
        .with_external_agents(Arc::clone(&services.external_agents))
        .with_antigravity_acp(Arc::clone(&services.antigravity_acp));
    let acp_bridge = escape_server::data::external_agents::spawn_bus_bridge(&state);

    state = state.with_plugins(Arc::new(escape_plugin::PluginRegistry::new()));

    let pruned = escape_runtime::cleanup_stale_job_logs(std::time::Duration::from_secs(24 * 3600));
    if pruned > 0 {
        tracing::debug!(removed = pruned, "cleaned stale job log files");
    }

    let runner = Arc::new(escape_runtime::ProcessJobRunner::unbound());
    runner.bind_context(Arc::clone(&services.config), Arc::clone(&services.store));
    let job_events = BusJobEvents::new(
        state.bus().clone(),
        directory.to_string_lossy().into_owned(),
        Some(Arc::clone(&services.store)),
    );
    let events: Arc<dyn escape_jobs::JobEvents> = Arc::new(job_events.clone());
    let runner_handle: Arc<dyn escape_jobs::JobRunner> = runner.clone();
    let clock: Arc<dyn escape_jobs::Clock> = Arc::new(escape_jobs::SystemClock);
    let jobs = Arc::new(
        escape_jobs::JobService::restore(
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
    escape_runtime::job::deploy::ensure_deploy_executor(
        &jobs,
        Arc::clone(&services.store),
        Arc::new(escape_server::BusSink::from_state(&state)),
    );
    if let Ok(manifest) = escape_config::load_workspace_manifest(directory)
        && escape_jobs::budgets_configured(&manifest.budgets)
    {
        jobs.set_budgets(manifest.budgets);
    }
    // Retain the last 24h of terminal jobs so post-restart/update forensics and
    // Session Audit remain accurate.
    let job_retention_cutoff = escape_types::now_millis().saturating_sub(24 * 3_600 * 1_000);
    if let Ok(cleaned) = services
        .store
        .delete_terminal_jobs_older_than(job_retention_cutoff)
        .await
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
