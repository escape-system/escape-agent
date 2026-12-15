//! `opencode serve`: bind the listener, wire services and shut down gracefully.

use std::sync::Arc;

use anyhow::Context;
use oc_server::{AppState, router};
use oc_types::{ServerInfo, ServerPaths};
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
    // canonical upstream env name; `OPENCODE_PASSWORD` keeps working through
    // clap. An explicit empty value disables auth (upstream `required()`).
    let channel = std::env::var("OPENCODE_CHANNEL").unwrap_or_else(|_| "latest".to_owned());
    let registration_path = service::registration_path(&channel);
    let registration = service::read(&registration_path).ok().flatten();
    let password = resolve_password(
        password,
        std::env::var("OPENCODE_SERVER_PASSWORD").ok(),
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
    let pty = Arc::new(oc_pty::PtyManager::new(oc_pty::PtyConfig::default()));
    let state = state.with_pty(pty.clone());
    let lsp = Arc::clone(&extensions.lsp);

    let service_id = format!("{}-{:x}", std::process::id(), oc_types::now_millis());
    if service_mode {
        write_service_registration(&registration_path, &service_id, &url, password.clone())?;
    }

    println!("opencode server listening on {url}");
    if password.is_none() {
        println!("authentication disabled (loopback only)");
    }

    let shutdown = CancellationToken::new();
    let restart = RestartCoordinator::new(shutdown.clone());
    extensions.jobs.set_restart_hook(restart.clone());

    let (result, restart_now) = {
        let schedule_runner = start_background_tasks(
            &state,
            &shutdown,
            service_mode.then_some((registration_path.as_path(), service_id.as_str())),
        );

        tokio::task::yield_now().await;
        oc_alloc::purge_idle_memory();
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            oc_alloc::purge_idle_memory();
        });
        let result = axum::serve(listener, router(state))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .await
            .context("serve");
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
                tracing::info!(exe = %exe.display(), "self-restart re-executing opencode serve");
                let err = std::process::Command::new(exe)
                    .args(std::env::args_os().skip(1))
                    .exec();
                return Err(anyhow::Error::new(err).context("re-exec opencode serve"));
            }
        }
    }
    Ok(())
}
