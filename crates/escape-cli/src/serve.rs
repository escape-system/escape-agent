//! `escape-agent serve`: bind the listener, wire services and shut down gracefully.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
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

/// Action decided for a requested self-restart.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RestartAction {
    /// No restart was requested.
    None,
    /// A supervisor manages the process (systemd `INVOCATION_ID` / `NOTIFY_SOCKET`);
    /// exit cleanly and let it respawn.
    ExitForSupervisor,
    /// Restart was requested, but the running executable could not be resolved.
    MissingExecutable,
    /// Unix: `exec` the same binary with the same arguments.
    Reexec { exe: PathBuf, args: Vec<OsString> },
    /// Windows: spawn the same binary detached with the same arguments.
    SpawnDetached { exe: PathBuf, args: Vec<OsString> },
}

/// Raw arguments preserved for the restarted process.
fn restart_arguments<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    args.into_iter().collect()
}

/// Whether the process runs under a supervisor that will respawn it.
fn supervised_restart<F>(get: F) -> bool
where
    F: Fn(&str) -> Option<OsString>,
{
    get("INVOCATION_ID").is_some() || get("NOTIFY_SOCKET").is_some()
}

/// Pure restart decision: `windows` carries `cfg!(windows)` in production so
/// tests can verify both platform actions (including argument preservation).
fn plan_restart(
    restart_now: bool,
    supervised: bool,
    exe: Option<PathBuf>,
    args: Vec<OsString>,
    windows: bool,
) -> RestartAction {
    if !restart_now {
        return RestartAction::None;
    }
    if supervised {
        return RestartAction::ExitForSupervisor;
    }
    let Some(exe) = exe else {
        return RestartAction::MissingExecutable;
    };
    if windows {
        RestartAction::SpawnDetached { exe, args }
    } else {
        RestartAction::Reexec { exe, args }
    }
}

fn finish_or_exec_restart(restart_now: bool) -> anyhow::Result<()> {
    let supervised = supervised_restart(|key| std::env::var_os(key));
    let exe = if restart_now && !supervised {
        Some(std::env::current_exe().context("resolve current binary for self-restart")?)
    } else {
        None
    };
    let action = plan_restart(
        restart_now,
        supervised,
        exe,
        restart_arguments(std::env::args_os().skip(1)),
        cfg!(windows),
    );
    match action {
        RestartAction::None => Ok(()),
        RestartAction::ExitForSupervisor => {
            tracing::info!("self-restart requested under supervisor; exiting cleanly for respawn");
            Ok(())
        }
        RestartAction::MissingExecutable => {
            anyhow::bail!("resolve current binary for self-restart")
        }
        RestartAction::Reexec { exe, args } => {
            tracing::info!(exe = %exe.display(), "self-restart re-executing escape-agent serve");
            exec_self_restart(&exe, &args)
        }
        RestartAction::SpawnDetached { exe, args } => {
            tracing::info!(exe = %exe.display(), "self-restart spawning detached escape-agent serve");
            spawn_detached_self_restart(&exe, &args)
        }
    }
}

#[cfg(unix)]
fn exec_self_restart(exe: &Path, args: &[OsString]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(args).exec();
    Err(anyhow::Error::new(err).context("re-exec escape-agent serve"))
}

#[cfg(not(unix))]
fn exec_self_restart(_exe: &Path, _args: &[OsString]) -> anyhow::Result<()> {
    anyhow::bail!("self-restart re-exec is only supported on unix")
}

/// Windows `DETACHED_PROCESS` creation flag: the restarted server has no console.
#[cfg(any(windows, test))]
const DETACHED_PROCESS: u32 = 0x0000_0008;
/// Windows `CREATE_NEW_PROCESS_GROUP` creation flag: own process group.
#[cfg(any(windows, test))]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Creation flags for the detached Windows self-restart spawn.
#[cfg(any(windows, test))]
const fn detached_creation_flags() -> u32 {
    DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
}

#[cfg(windows)]
fn spawn_detached_self_restart(exe: &Path, args: &[OsString]) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(detached_creation_flags())
        .spawn()
        .with_context(|| format!("spawn detached {} for self-restart", exe.display()))?;
    Ok(())
}

#[cfg(not(windows))]
fn spawn_detached_self_restart(_exe: &Path, _args: &[OsString]) -> anyhow::Result<()> {
    anyhow::bail!("detached self-restart is only supported on windows")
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

    #[test]
    fn restart_plan_preserves_arguments_for_reexec_and_detached_spawn() {
        let exe = PathBuf::from("/opt/escape-agent/escape-agent");
        let args: Vec<OsString> = ["serve", "--port", "4096", "--directory", "/work dir"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            plan_restart(false, false, Some(exe.clone()), args.clone(), false),
            RestartAction::None
        );
        assert_eq!(
            plan_restart(true, true, Some(exe.clone()), args.clone(), false),
            RestartAction::ExitForSupervisor
        );
        assert_eq!(
            plan_restart(true, false, Some(exe.clone()), args.clone(), false),
            RestartAction::Reexec {
                exe: exe.clone(),
                args: args.clone(),
            }
        );
        assert_eq!(
            plan_restart(true, false, Some(exe.clone()), args.clone(), true),
            RestartAction::SpawnDetached {
                exe: exe.clone(),
                args: args.clone(),
            }
        );
        assert_eq!(
            plan_restart(true, false, None, args, true),
            RestartAction::MissingExecutable
        );
    }

    #[test]
    fn restart_arguments_preserve_raw_os_arguments() {
        let raw = vec![
            OsString::from("serve"),
            OsString::from("--port"),
            OsString::from("4096"),
            OsString::from("--directory"),
            OsString::from("/tmp/space dir"),
        ];
        assert_eq!(restart_arguments(raw.clone()), raw);
    }

    #[test]
    fn supervised_restart_detects_systemd_markers() {
        assert!(supervised_restart(|key| {
            (key == "INVOCATION_ID").then(|| OsString::from("unit"))
        }));
        assert!(supervised_restart(|key| {
            (key == "NOTIFY_SOCKET").then(|| OsString::from("/run/systemd/notify"))
        }));
        assert!(!supervised_restart(|_| None));
    }

    #[test]
    fn detached_spawn_uses_detached_process_and_new_process_group_flags() {
        assert_eq!(detached_creation_flags(), 0x0000_0208);
    }
}
