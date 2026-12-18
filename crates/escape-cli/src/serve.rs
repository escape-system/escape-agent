//! `escape-agent serve`: bind the listener, wire services and shut down gracefully.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use escape_server::{AppState, router};
use escape_types::{EventEnvelope, ServerInfo, ServerPaths};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::auth::resolve_password;
use crate::bootstrap::{
    attach_extensions, attach_runtime, open_services, shutdown_services, start_background_tasks,
};
use crate::cli::ServeOptions;
use crate::job::RestartCoordinator;
use crate::net::bind_with_fallback;
use crate::service;

pub(crate) async fn serve(options: ServeOptions) -> anyhow::Result<()> {
    let ServeOptions {
        hostname,
        port,
        password,
        directory,
        web_dist,
        cors,
        service_mode,
        db,
    } = options;

    let directory = match directory {
        Some(path) => path,
        None => std::env::current_dir().context("resolve working directory")?,
    };
    // Keep `AppState.directory` absolute: location resolution joins it against
    // itself for requests without an explicit directory, and config discovery
    // should not depend on the process cwd changing later.
    let directory = std::path::absolute(&directory)
        .with_context(|| format!("resolve directory {}", directory.display()))?;

    let listener = bind_with_fallback(&hostname, port).await?;
    let local = listener.local_addr().context("read bound address")?;
    let url = format!("http://{hostname}:{}", local.port());

    // A managed service keeps the password it registered before, so a restart
    // does not invalidate the browser session/pairing links. The alias is the
    // canonical upstream env name; `ESCAPE_PASSWORD` keeps working through
    // clap. An explicit empty value disables auth (upstream `required()`).
    let channel = std::env::var("ESCAPE_CHANNEL").unwrap_or_else(|_| "latest".to_owned());
    let registration_path = service::registration_path(&channel);
    let registration = service::read(&registration_path).ok().flatten();
    let password = resolve_password(
        password,
        std::env::var("ESCAPE_SERVER_PASSWORD").ok(),
        service_mode,
        registration.as_ref(),
    );

    let info = ServerInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        hostname: Some(hostname.clone()),
        urls: vec![url.clone()],
        paths: ServerPaths {
            tmp: std::env::temp_dir().to_string_lossy().into_owned(),
        },
        capabilities: None,
    };

    let services = open_services(&directory, db).await?;
    let state = AppState::new(info, password.clone(), directory.clone())
        .with_port(local.port())
        .with_cors_origins(cors)
        .with_store(services.store.clone())
        .with_config(services.config.clone())
        .with_catalog_cell(services.catalog.clone());
    let mut state = state;
    if let Some(web_dist) = web_dist.or_else(crate::paths::discover_web_dist) {
        state = state.with_web_dist(web_dist);
    }

    // Extensions own MCP, LSP, plugins, ACP, and the job conveyor service.
    let (state, mut extensions) = attach_extensions(state, &services, &directory).await?;
    let (state, runtime, broker) = attach_runtime(state, &services, &extensions).await?;
    extensions.mcp_bridge_file =
        crate::bootstrap::attach_acp_mcp_bridge(&state, &extensions.antigravity_acp);
    let pty = Arc::new(escape_pty::PtyManager::new(escape_pty::PtyConfig::default()));
    let state = state.with_pty(pty.clone());
    let lsp = Arc::clone(&extensions.lsp);

    let service_id = format!("{}-{:x}", std::process::id(), escape_types::now_millis());
    if service_mode {
        write_service_registration(&registration_path, &service_id, &url, password.clone())?;
    }

    println!("escape-agent server listening on {url}");
    if password.is_none() {
        println!("authentication disabled (loopback only)");
    }

    let shutdown = CancellationToken::new();
    let (config_stop_tx, config_stop_rx) = tokio::sync::watch::channel(false);
    escape_server::spawn_config_sync(state.clone(), config_stop_rx);
    let restart = RestartCoordinator::new(shutdown.clone());
    extensions.jobs.set_restart_hook(restart.clone());

    let (result, restart_now) = {
        let schedule_runner = start_background_tasks(
            &state,
            &shutdown,
            service_mode.then_some((registration_path.as_path(), service_id.as_str())),
        );

        tokio::task::yield_now().await;
        escape_alloc::purge_idle_memory();
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            escape_alloc::purge_idle_memory();
        });
        let idle_purge = spawn_idle_purge(state.bus().subscribe(), shutdown.clone());
        let result = axum::serve(listener, router(state))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .await
            .context("serve");
        idle_purge.abort();
        let _ = config_stop_tx.send(true);
        shutdown_services(schedule_runner, &lsp, &extensions, &runtime, &pty, &broker).await;
        if service_mode {
            service::remove_if_owned(&registration_path, &service_id);
        }
        drop(services);
        (result, restart.was_requested())
    };
    result?;
    finish_or_exec_restart(restart_now)
}

/// Minimum interval between idle purges driven by terminal execution events.
const IDLE_PURGE_MIN_INTERVAL: Duration = Duration::from_secs(3);

/// Terminal per-session execution events emitted by the runtime's settle path.
fn is_terminal_execution_kind(kind: &str) -> bool {
    matches!(
        kind,
        "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted"
    )
}

fn spawn_idle_purge(
    events: broadcast::Receiver<Arc<EventEnvelope>>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_idle_purge(
        events,
        shutdown,
        IDLE_PURGE_MIN_INTERVAL,
        escape_alloc::purge_idle_memory,
    ))
}

/// Release allocator page caches after terminal session executions, at most
/// once per `min_interval`, and stop promptly on shutdown.
async fn run_idle_purge(
    mut events: broadcast::Receiver<Arc<EventEnvelope>>,
    shutdown: CancellationToken,
    min_interval: Duration,
    mut purge: impl FnMut() + Send,
) {
    let mut last_purge: Option<tokio::time::Instant> = None;
    loop {
        let event = tokio::select! {
            () = shutdown.cancelled() => break,
            received = events.recv() => match received {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
        if !is_terminal_execution_kind(event.kind.as_str()) {
            continue;
        }
        if let Some(last) = last_purge {
            let elapsed = last.elapsed();
            if elapsed < min_interval {
                let wait = min_interval.saturating_sub(elapsed);
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(wait) => {}
                }
            }
        }
        purge();
        last_purge = Some(tokio::time::Instant::now());
    }
}

fn write_service_registration(
    path: &std::path::Path,
    service_id: &str,
    url: &str,
    password: Option<String>,
) -> anyhow::Result<()> {
    let registration = service::ServiceRegistration {
        id: service_id.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        url: url.to_owned(),
        pid: std::process::id(),
        password,
    };
    service::write(path, &registration).with_context(|| format!("write {}", path.display()))?;
    println!("service registration: {}", path.display());
    Ok(())
}

#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn finish_or_exec_restart(restart_now: bool) -> anyhow::Result<()> {
    if restart_now {
        let supervised = std::env::var_os("INVOCATION_ID").is_some()
            || std::env::var_os("NOTIFY_SOCKET").is_some();
        if supervised {
            tracing::info!("self-restart requested under supervisor; exiting cleanly for respawn");
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                let exe =
                    std::env::current_exe().context("resolve current binary for self-restart")?;
                tracing::info!(exe = %exe.display(), "self-restart re-executing escape-agent serve");
                let err = std::process::Command::new(exe)
                    .args(std::env::args_os().skip(1))
                    .exec();
                return Err(anyhow::Error::new(err).context("re-exec escape-agent serve"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use escape_types::EventEnvelope;
    use serde_json::json;
    use tokio::sync::broadcast;

    use super::*;

    #[test]
    fn terminal_execution_kinds_are_recognized() {
        for kind in [
            "session.execution.succeeded",
            "session.execution.failed",
            "session.execution.interrupted",
        ] {
            assert!(is_terminal_execution_kind(kind), "{kind}");
        }
        for kind in [
            "session.idle",
            "session.status",
            "session.execution.started",
        ] {
            assert!(!is_terminal_execution_kind(kind), "{kind}");
        }
    }

    #[tokio::test]
    async fn idle_purge_is_throttled_and_cancellation_aware() {
        let (tx, rx) = broadcast::channel(16);
        let shutdown = CancellationToken::new();
        let purges = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&purges);
        let handle = tokio::spawn(run_idle_purge(
            rx,
            shutdown.clone(),
            Duration::from_millis(100),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        ));

        tx.send(Arc::new(EventEnvelope::now("session.idle", json!({}))))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(purges.load(Ordering::SeqCst), 0);

        tx.send(Arc::new(EventEnvelope::now(
            "session.execution.succeeded",
            json!({}),
        )))
        .unwrap();
        wait_for_purges(&purges, 1).await;

        tx.send(Arc::new(EventEnvelope::now(
            "session.execution.failed",
            json!({}),
        )))
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            purges.load(Ordering::SeqCst),
            1,
            "terminal events inside the interval must not purge immediately"
        );
        wait_for_purges(&purges, 2).await;

        shutdown.cancel();
        handle.await.unwrap();
        let settled = purges.load(Ordering::SeqCst);
        let _ = tx.send(Arc::new(EventEnvelope::now(
            "session.execution.interrupted",
            json!({}),
        )));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(purges.load(Ordering::SeqCst), settled);
    }

    async fn wait_for_purges(counter: &AtomicUsize, expected: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while counter.load(Ordering::SeqCst) < expected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {expected} purge(s)"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}
