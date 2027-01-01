mod download;
mod github;
mod state;
mod swap;
#[cfg(test)]
mod tests;
mod watchdog;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use escape_config::{ConfigService, UpdateApplyPolicy, UpdatesConfig};
use escape_runtime::Runtime;
use escape_server::{
    AppState, PermissionBroker, UpdateAccepted, UpdateApplyRequest, UpdateController,
    UpdateRollbackRequest,
};
use escape_store::Store;
use escape_types::{EventEnvelope, EventLocation, now_millis};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::cli::UpdateCommand;
use crate::job::RestartCoordinator;

pub(crate) use state::UpdatePhase;
use state::{
    UpdateResumeSnapshot, UpdateState, load_json, load_state, resume_snapshot_path, save_json,
    state_path, updates_dir,
};

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Host self-update controller attached to `AppState` and driven by `serve`.
#[derive(Clone)]
pub(crate) struct UpdateService {
    inner: Arc<Inner>,
}

struct Inner {
    data_dir: PathBuf,
    db_path: Option<PathBuf>,
    web_dist_override: Option<PathBuf>,
    api_base: String,
    allow_loopback: bool,
    config: Arc<ConfigService>,
    store: Arc<Store>,
    runtime: Arc<Runtime>,
    permissions: Arc<PermissionBroker>,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    directory: PathBuf,
    hostname: String,
    port: u16,
    password: Option<String>,
    server_args: Vec<String>,
    supervised: bool,
    restart: Arc<RestartCoordinator>,
    state: Mutex<UpdateState>,
    op_lock: tokio::sync::Mutex<()>,
}

impl UpdateService {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        data_dir: PathBuf,
        db_path: Option<PathBuf>,
        web_dist_override: Option<PathBuf>,
        server_state: &AppState,
        runtime: Arc<Runtime>,
        permissions: Arc<PermissionBroker>,
        restart: Arc<RestartCoordinator>,
        hostname: String,
        port: u16,
        server_args: Vec<String>,
        supervised: bool,
    ) -> Self {
        let loaded = load_state(&data_dir);
        let config = server_state
            .config()
            .cloned()
            .expect("config service attached in serve");
        let store = server_state
            .store()
            .cloned()
            .expect("store attached in serve");
        Self {
            inner: Arc::new(Inner {
                data_dir,
                db_path,
                web_dist_override,
                api_base: github::DEFAULT_GITHUB_API_BASE.to_owned(),
                allow_loopback: false,
                config,
                store,
                runtime,
                permissions,
                bus: server_state.bus().clone(),
                directory: server_state.directory().to_path_buf(),
                hostname,
                port,
                password: server_state.password().map(str::to_owned),
                server_args,
                supervised,
                restart,
                state: Mutex::new(loaded),
                op_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    fn updates_config(&self) -> UpdatesConfig {
        UpdatesConfig::from_merged(&self.inner.config.merged())
    }

    fn github_token() -> Option<String> {
        std::env::var("ESCAPE_GITHUB_TOKEN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn state_file(&self) -> PathBuf {
        state_path(&self.inner.data_dir)
    }

    fn persist_state(&self, state: &UpdateState) {
        if let Err(error) = save_json(&self.state_file(), state) {
            tracing::warn!(%error, "failed to persist update-state.json");
        }
    }

    fn emit(&self, kind: &str, data: Value) {
        let mut env = EventEnvelope::now(kind, data);
        env.location = Some(EventLocation {
            directory: self.inner.directory.to_string_lossy().into_owned(),
        });
        let _ = self.inner.bus.send(Arc::new(env));
    }

    fn set_phase(&self, phase: UpdatePhase, downloaded: Option<u64>, total: Option<u64>) {
        let (update_id, target) = {
            let mut st = self.inner.state.lock().expect("update state");
            st.phase = phase;
            if downloaded.is_some() {
                st.downloaded_bytes = downloaded;
            }
            if total.is_some() {
                st.total_bytes = total;
            }
            self.persist_state(&st);
            (st.update_id.clone(), st.to_version.clone())
        };
        let mut payload = json!({
            "phase": phase.as_str(),
        });
        if let Some(id) = update_id {
            payload["id"] = json!(id);
        }
        if let Some(ver) = target {
            payload["targetVersion"] = json!(ver);
        }
        if let Some(dl) = downloaded {
            payload["downloadedBytes"] = json!(dl);
        }
        if let Some(tot) = total {
            payload["totalBytes"] = json!(tot);
        }
        self.emit("update.phase", payload);
    }

    fn fail_update(&self, err: &anyhow::Error) {
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.last_error = Some(format!("{err:#}"));
        }
        self.set_phase(UpdatePhase::Failed, None, None);
    }

    /// Run self-health checks & verbatim exact resume on boot if an update or
    /// rollback restart just happened.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn complete_boot_verification(&self) {
        if let Ok(exe) = swap::resolve_target_exe() {
            swap::cleanup_old_binaries(&exe);
        }
        let snapshot_state = self.inner.state.lock().expect("update state").clone();
        let rolled_back = snapshot_state.phase == UpdatePhase::RollingBack;
        if !matches!(
            snapshot_state.phase,
            UpdatePhase::Restarting | UpdatePhase::HealthChecking | UpdatePhase::RollingBack
        ) {
            return;
        }
        let update_id = snapshot_state
            .update_id
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());
        let from_ver = snapshot_state
            .from_version
            .clone()
            .unwrap_or_else(|| CURRENT_VERSION.to_owned());
        let to_ver = snapshot_state
            .to_version
            .clone()
            .unwrap_or_else(|| CURRENT_VERSION.to_owned());

        if !rolled_back {
            {
                let mut st = self.inner.state.lock().expect("update state");
                st.phase = UpdatePhase::HealthChecking;
                st.new_pid = Some(std::process::id());
                self.persist_state(&st);
            }
            if let Err(error) = self.verify_local_http(&to_ver).await {
                let watchdog_alive = snapshot_state.watchdog_pid.is_some_and(watchdog::pid_alive);
                if watchdog_alive {
                    tracing::error!(
                        %error,
                        "self-update self-health check failed; awaiting update-watchdog rollback"
                    );
                    let mut st = self.inner.state.lock().expect("update state");
                    st.last_error = Some(error.to_string());
                    self.persist_state(&st);
                    return;
                }
                if snapshot_state.bin_backup_path.is_some() {
                    let reason = format!(
                        "self-health check failed without a running update-watchdog: {error}"
                    );
                    tracing::error!(%error, "self-update self-health check failed with no live watchdog; triggering in-process rollback");
                    match swap::restore_from_backups(&snapshot_state, false) {
                        Ok(()) => {
                            let mut st = self.inner.state.lock().expect("update state");
                            st.quarantine(&to_ver, reason.clone(), now_millis());
                            st.phase = UpdatePhase::RollingBack;
                            st.rollback_reason = Some(reason);
                            let reason = st.rollback_reason.clone();
                            st.last_error = reason;
                            st.new_pid = None;
                            st.watchdog_pid = None;
                            self.persist_state(&st);
                            self.inner
                                .restart
                                .request_update_restart(Duration::from_millis(500));
                        }
                        Err(rb_err) => {
                            tracing::error!(%rb_err, "in-process rollback restore failed");
                            {
                                let mut st = self.inner.state.lock().expect("update state");
                                st.last_error =
                                    Some(format!("{reason}; rollback failed: {rb_err:#}"));
                                st.phase = UpdatePhase::Failed;
                                st.watchdog_pid = None;
                                self.persist_state(&st);
                            }
                            self.inner.runtime.resume_and_wake_after_update().await;
                        }
                    }
                    return;
                }
                tracing::error!(
                    %error,
                    "self-update self-health check failed; no watchdog or backup available for rollback"
                );
                {
                    let mut st = self.inner.state.lock().expect("update state");
                    st.last_error = Some(error.to_string());
                    st.phase = UpdatePhase::Failed;
                    st.watchdog_pid = None;
                    self.persist_state(&st);
                }
                self.inner.runtime.resume_and_wake_after_update().await;
                return;
            }
        }

        // Transition out of `health_checking` so watchdog exits cleanly.
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.phase = UpdatePhase::Resuming;
            st.new_pid = Some(std::process::id());
            self.persist_state(&st);
        }

        let mut resumed_sessions = 0_usize;
        let mut requeued_jobs = 0_usize;
        let mut restored_permissions = 0_usize;
        if let Some(snap_path) = snapshot_state.resume_snapshot_path.as_deref()
            && let Ok(Some(resume_snap)) = load_json::<UpdateResumeSnapshot>(snap_path)
        {
            restored_permissions = self
                .inner
                .permissions
                .restore_pending(resume_snap.permissions);
            let downtime_ms = now_millis().saturating_sub(resume_snap.captured_at);
            match self
                .inner
                .runtime
                .resume_from_update_snapshot(
                    &escape_runtime::UpdateResumeContext {
                        update_id: &update_id,
                        from_version: &from_ver,
                        to_version: &to_ver,
                        downtime_ms,
                        restored_permissions,
                        rolled_back,
                        rollback_reason: snapshot_state.rollback_reason.as_deref(),
                    },
                    &resume_snap.runtime,
                )
                .await
            {
                Ok(summary) => {
                    resumed_sessions = summary.resumed_sessions;
                    requeued_jobs = summary.requeued_jobs;
                }
                Err(error) => {
                    tracing::warn!(%error, "update resume replay encountered an error");
                }
            }
            let _ = tokio::fs::remove_file(snap_path).await;
        } else {
            self.inner.runtime.resume_and_wake_after_update().await;
        }

        let downtime_ms = snapshot_state
            .started_ms
            .map_or(0, |start| now_millis().saturating_sub(start));
        let final_phase = if rolled_back {
            UpdatePhase::RolledBack
        } else {
            UpdatePhase::Succeeded
        };
        let keep = self.updates_config().keep_backups;
        if let Some(bin) = snapshot_state.bin_path.as_deref() {
            swap::prune_backups(bin, keep);
        }
        if let Some(web) = snapshot_state.web_dist_path.as_deref() {
            swap::prune_backups(web, keep);
        }
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.phase = final_phase;
            st.resume_snapshot_path = None;
            st.watchdog_pid = None;
            st.last_error = if rolled_back {
                snapshot_state.rollback_reason.clone()
            } else {
                None
            };
            self.persist_state(&st);
        }
        if rolled_back {
            self.emit(
                "update.rolled_back",
                json!({
                    "id": update_id,
                    "attemptedVersion": to_ver,
                    "restoredVersion": from_ver,
                    "reason": snapshot_state.rollback_reason.unwrap_or_else(|| "health gate failed".to_owned()),
                }),
            );
        } else {
            self.emit(
                "update.completed",
                json!({
                    "id": update_id,
                    "fromVersion": from_ver,
                    "toVersion": to_ver,
                    "downtimeMs": downtime_ms,
                    "resumedSessions": resumed_sessions,
                    "restoredPermissions": restored_permissions,
                    "requeuedJobs": requeued_jobs,
                    "webDistUpdated": snapshot_state.web_dist_updated,
                }),
            );
        }
    }

    async fn verify_local_http(&self, expected_version: &str) -> Result<()> {
        let host = if self.inner.hostname == "0.0.0.0" || self.inner.hostname == "::" {
            "127.0.0.1"
        } else {
            self.inner.hostname.as_str()
        };
        let base = format!("http://{host}:{}", self.inner.port);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .context("build self-health client")?;
        let mut last_err = None;
        for attempt in 0..10 {
            let root_ok = client
                .get(format!("{base}/"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            let mut info_req = client.get(format!("{base}/api/info"));
            if let Some(pw) = self.inner.password.as_deref() {
                let user = std::env::var("ESCAPE_SERVER_USERNAME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "opencode".to_owned());
                info_req = info_req.basic_auth(user, Some(pw));
            }
            match info_req.send().await {
                Ok(resp) if root_ok && resp.status().is_success() => {
                    let body: Value = resp.json().await.context("parse /api/info")?;
                    let got_ver = body
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let got_pid = body.get("pid").and_then(Value::as_u64).unwrap_or(0);
                    if got_ver == expected_version && got_pid == u64::from(std::process::id()) {
                        return Ok(());
                    }
                    last_err = Some(anyhow::anyhow!(
                        "/api/info mismatch: version={got_ver} (want {expected_version}), pid={got_pid} (want {})",
                        std::process::id()
                    ));
                }
                Ok(resp) => {
                    last_err = Some(anyhow::anyhow!(
                        "health probe HTTP status: / ok={root_ok}, /api/info={}",
                        resp.status()
                    ));
                }
                Err(err) => last_err = Some(anyhow::anyhow!(err)),
            }
            let backoff = Duration::from_millis((250_u64 * (1_u64 << attempt.min(4))).min(3_000));
            tokio::time::sleep(backoff).await;
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("self-health check failed")))
    }
}
