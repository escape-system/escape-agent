//! Server lifecycle: background tasks and ordered shutdown.

use escape_server::AppState;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::catalog::spawn_catalog_refresh_loop;
use super::runtime::Extensions;
use crate::service;

/// Stop everything spawned for the server, in dependency order.
pub(crate) async fn shutdown_services(
    automation_runner: Option<JoinHandle<()>>,
    lsp: &escape_lsp::LspSupervisor,
    extensions: &Extensions,
    runtime: &escape_runtime::Runtime,
    pty: &escape_pty::PtyManager,
    broker: &escape_server::PermissionBroker,
) {
    if let Some(handle) = automation_runner {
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

/// Spawn the ctrl-c watcher, the managed-service registration watcher and the
/// durable automation scheduler. Returns the scheduler handle so shutdown can
/// abort it.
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
    state
        .automations()
        .map(|automations| tokio::spawn(automations.run(shutdown.clone())))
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
