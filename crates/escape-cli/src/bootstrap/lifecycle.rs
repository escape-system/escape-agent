//! Server lifecycle: background tasks and ordered shutdown.

use std::time::Duration;

use escape_server::AppState;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::catalog::spawn_catalog_refresh_loop;
use super::runtime::Extensions;
use crate::paths::find_ripwire_binary;
use crate::service;

const RIPWIRE_PREINSTALL_DELAY: Duration = Duration::from_secs(5);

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
    spawn_ripwire_preinstall(shutdown.clone());
    state
        .automations()
        .map(|automations| tokio::spawn(automations.run(shutdown.clone())))
}

fn should_preinstall_ripwire(auto_install: bool, already_installed: bool) -> bool {
    auto_install && !already_installed
}

/// Fire-and-forget post-boot `ripwire` pre-installation so startup makes zero
/// network calls and never fails when offline or cancelled.
fn spawn_ripwire_preinstall(shutdown: CancellationToken) {
    if !should_preinstall_ripwire(
        escape_tools::code_map::auto_install_enabled(),
        find_ripwire_binary().is_some(),
    ) {
        return;
    }
    tokio::spawn(async move {
        run_ripwire_preinstall(RIPWIRE_PREINSTALL_DELAY, shutdown).await;
    });
}

async fn run_ripwire_preinstall(delay: Duration, shutdown: CancellationToken) {
    tokio::select! {
        () = tokio::time::sleep(delay) => {}
        () = shutdown.cancelled() => {
            tracing::debug!("ripwire background pre-install cancelled before start");
            return;
        }
    }
    if find_ripwire_binary().is_some() {
        return;
    }
    match escape_tools::code_map::ensure_ripwire_installed(Some(&shutdown)).await {
        Ok(path) => {
            tracing::info!(path = %path.display(), "ripwire pre-installed in background");
        }
        Err(err) if err.code == "cancelled" => {
            tracing::debug!("ripwire background pre-install cancelled");
        }
        Err(err) => {
            tracing::warn!(
                code = err.code,
                install_command = err.install_command,
                "ripwire background pre-install failed: {}",
                err.message
            );
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ripwire_preinstall_gate_respects_flag_and_presence() {
        assert!(should_preinstall_ripwire(true, false));
        assert!(!should_preinstall_ripwire(false, false));
        assert!(!should_preinstall_ripwire(true, true));
        assert!(!should_preinstall_ripwire(false, true));
    }

    #[tokio::test]
    async fn ripwire_preinstall_cancels_cleanly_during_delay() {
        let token = CancellationToken::new();
        let child_token = token.clone();
        let handle = tokio::spawn(async move {
            run_ripwire_preinstall(Duration::from_secs(60), child_token).await;
        });
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("task should cancel promptly")
            .expect("task should not panic");
    }
}
