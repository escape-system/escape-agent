//! Public GitHub Releases self-updater, background auto-update loop, and
//! verbatim exact resume orchestrator (`docs/36-self-update.md`).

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
            let _ = std::fs::remove_file(snap_path);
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

    /// Background conditional polling & automatic update loop.
    pub(crate) fn spawn_background_loop(self, shutdown: CancellationToken) {
        tokio::spawn(async move {
            // Brief settle delay after boot so listeners and sessions stabilize.
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(20)) => {}
            }
            loop {
                let cfg = self.updates_config();
                if cfg.enabled {
                    match self.check_inner().await {
                        Ok(payload) => {
                            let available = payload
                                .get("updateAvailable")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let quarantined = payload
                                .get("quarantined")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if available
                                && !quarantined
                                && cfg.auto_update
                                && cfg.apply_policy != UpdateApplyPolicy::NotifyOnly
                            {
                                let can_apply = if cfg.apply_policy == UpdateApplyPolicy::IdleOnly {
                                    self.inner.runtime.is_idle_for_update().await
                                } else {
                                    true
                                };
                                if can_apply {
                                    let target = payload
                                        .get("latestVersion")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned);
                                    if let Err(error) = self
                                        .execute_apply_with_policy(
                                            UpdateApplyRequest {
                                                version: target,
                                                force: false,
                                                drain_grace_seconds: Some(cfg.drain_grace_seconds),
                                            },
                                            cfg.apply_policy == UpdateApplyPolicy::IdleOnly,
                                        )
                                        .await
                                    {
                                        tracing::warn!(%error, "auto-update apply failed");
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            tracing::debug!(%error, "periodic GitHub release check failed");
                        }
                    }
                }
                let sleep_secs = self.updates_config().check_interval_seconds.max(300);
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                }
            }
        });
    }

    async fn check_inner(&self) -> Result<Value> {
        let cfg = self.updates_config();
        let previous_etag = self.inner.state.lock().expect("update state").etag.clone();
        let client = github::build_api_client()?;
        let res = github::check_latest_release(
            &client,
            &self.inner.api_base,
            cfg.channel,
            previous_etag.as_deref(),
            Self::github_token().as_deref(),
            std::env::consts::OS,
            std::env::consts::ARCH,
        )
        .await?;
        let now = now_millis();
        let (latest, release_url, notes, etag, update_available, quarantined) = match res {
            github::CheckResult::NotModified { etag } => {
                let st = self.inner.state.lock().expect("update state");
                let latest = st.latest_available.clone();
                let available = latest
                    .as_deref()
                    .is_some_and(|v| github::is_newer(v, CURRENT_VERSION));
                let quar = latest.as_deref().is_some_and(|v| st.is_quarantined(v));
                (
                    latest,
                    st.release_url.clone(),
                    st.release_notes.clone(),
                    etag,
                    available,
                    quar,
                )
            }
            github::CheckResult::Release(info) => {
                let available = github::is_newer(&info.version, CURRENT_VERSION);
                let quar = self
                    .inner
                    .state
                    .lock()
                    .expect("update state")
                    .is_quarantined(&info.version);
                (
                    Some(info.version),
                    Some(info.html_url),
                    info.body,
                    info.etag,
                    available,
                    quar,
                )
            }
        };
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.last_checked_ms = Some(now);
            st.etag.clone_from(&etag);
            st.latest_available.clone_from(&latest);
            st.release_url.clone_from(&release_url);
            st.release_notes.clone_from(&notes);
            if update_available && !quarantined && !st.phase.is_in_flight() {
                st.phase = UpdatePhase::Available;
            }
            self.persist_state(&st);
        }
        if update_available && !quarantined {
            self.emit(
                "update.available",
                json!({
                    "currentVersion": CURRENT_VERSION,
                    "targetVersion": latest,
                    "releaseUrl": release_url,
                    "notes": notes,
                }),
            );
        }
        Ok(json!({
            "currentVersion": CURRENT_VERSION,
            "latestVersion": latest,
            "updateAvailable": update_available,
            "quarantined": quarantined,
            "releaseUrl": release_url,
            "checkedAt": now,
        }))
    }

    async fn execute_apply(&self, req: UpdateApplyRequest) -> Result<UpdateAccepted> {
        self.execute_apply_with_policy(req, false).await
    }

    #[allow(clippy::too_many_lines)]
    async fn execute_apply_with_policy(
        &self,
        req: UpdateApplyRequest,
        require_idle_before_drain: bool,
    ) -> Result<UpdateAccepted> {
        let _guard = self.inner.op_lock.lock().await;
        let cfg = self.updates_config();
        let api_client = github::build_api_client()?;
        let token = Self::github_token();
        let release = match req
            .version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tag) => {
                github::fetch_release_by_tag(
                    &api_client,
                    &self.inner.api_base,
                    tag,
                    token.as_deref(),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                )
                .await?
            }
            None => match github::check_latest_release(
                &api_client,
                &self.inner.api_base,
                cfg.channel,
                None,
                token.as_deref(),
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .await?
            {
                github::CheckResult::Release(info) => *info,
                github::CheckResult::NotModified { .. } => {
                    bail!("unexpected 304 without If-None-Match")
                }
            },
        };
        if !req.force && !github::is_newer(&release.version, CURRENT_VERSION) {
            bail!(
                "already running {CURRENT_VERSION}; target {} is not newer",
                release.version
            );
        }
        if !req.force
            && self
                .inner
                .state
                .lock()
                .expect("update state")
                .is_quarantined(&release.version)
        {
            bail!(
                "release {} is quarantined after a previous failed health gate; pass force=true or unquarantine first",
                release.version
            );
        }

        let update_id = format!("upd_{}", escape_types::EventId::new().as_str());
        let ts = now_millis().to_string();
        let work_dir = updates_dir(&self.inner.data_dir).join(&update_id);
        let archive_path = work_dir.join(&release.archive.name);
        let extract_dir = work_dir.join("extracted");

        {
            let mut st = self.inner.state.lock().expect("update state");
            st.update_id = Some(update_id.clone());
            st.from_version = Some(CURRENT_VERSION.to_owned());
            st.to_version = Some(release.version.clone());
            st.release_url = Some(release.html_url.clone());
            st.started_ms = Some(now_millis());
            st.health_timeout_seconds = cfg.health_timeout_seconds;
            st.last_error = None;
            st.rollback_reason = None;
            self.persist_state(&st);
        }

        self.set_phase(UpdatePhase::Downloading, Some(0), release.archive.size);
        let dl_client = match download::build_download_client(self.inner.allow_loopback) {
            Ok(client) => client,
            Err(err) => {
                self.fail_update(&err);
                return Err(err);
            }
        };
        let sums_text = match download::fetch_text_pinned(
            &dl_client,
            &release.sha256sums.url,
            token.as_deref(),
            self.inner.allow_loopback,
        )
        .await
        {
            Ok(text) => text,
            Err(err) => {
                self.fail_update(&err);
                return Err(err);
            }
        };
        let expected_sha = match github::parse_sha256sums(&sums_text, &release.archive.name)
            .with_context(|| format!("SHA256SUMS missing entry for `{}`", release.archive.name))
        {
            Ok(sha) => sha,
            Err(err) => {
                self.fail_update(&err);
                return Err(err);
            }
        };
        let this = self.clone();
        if let Err(err) = download::download_verified(
            &dl_client,
            &release.archive.url,
            &archive_path,
            &expected_sha,
            token.as_deref(),
            self.inner.allow_loopback,
            |downloaded, total| {
                this.set_phase(UpdatePhase::Downloading, Some(downloaded), total);
            },
        )
        .await
        {
            let _ = std::fs::remove_dir_all(&work_dir);
            self.fail_update(&err);
            return Err(err);
        }

        self.set_phase(UpdatePhase::Verifying, None, None);
        let staged = match swap::extract_and_locate(
            &archive_path,
            &extract_dir,
            release.format,
            &release.version,
        ) {
            Ok(staged) => staged,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&work_dir);
                self.fail_update(&err);
                return Err(err);
            }
        };
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.sha256 = Some(expected_sha);
            st.phase = UpdatePhase::Staged;
            self.persist_state(&st);
        }

        // Re-check idle state after download/verification completes so an
        // `idle_only` auto-update does not drain work that started mid-download.
        if require_idle_before_drain && !self.inner.runtime.is_idle_for_update().await {
            let _ = std::fs::remove_dir_all(&work_dir);
            self.set_phase(UpdatePhase::Available, None, None);
            bail!(
                "server became busy during download; deferring idle_only auto-update to {}",
                release.version
            );
        }

        // Wait briefly for short active turns to hit clean boundaries while holding new wakeups.
        self.set_phase(UpdatePhase::Draining, None, None);
        self.inner.runtime.pause_admission_for_update();
        let grace = Duration::from_secs(
            req.drain_grace_seconds
                .unwrap_or(cfg.drain_grace_seconds)
                .min(600),
        );
        let _drained = self.inner.runtime.wait_for_update_drain(grace).await;

        self.set_phase(UpdatePhase::Snapshotting, None, None);
        let runtime_snap = self.inner.runtime.snapshot_for_update().await;
        let perm_snap = self.inner.permissions.snapshot_pending();
        let snap_path = resume_snapshot_path(&self.inner.data_dir, &update_id);
        let resume_snap = UpdateResumeSnapshot {
            update_id: update_id.clone(),
            from_version: CURRENT_VERSION.to_owned(),
            to_version: release.version.clone(),
            captured_at: now_millis(),
            runtime: runtime_snap.clone(),
            permissions: perm_snap,
        };
        if let Err(err) = save_json(&snap_path, &resume_snap) {
            let _ = std::fs::remove_dir_all(&work_dir);
            self.inner.runtime.resume_and_wake_after_update().await;
            self.fail_update(&err);
            return Err(err);
        }

        // Consistent online SQLite backup before swapping binary (in case new release migrates schema).
        let (db_backup_path, pre_user_ver) = if self.inner.db_path.is_some() {
            let bak = self.inner.data_dir.join("backups").join(format!(
                "escape.db.pre-{CURRENT_VERSION}-to-{}-{ts}",
                release.version
            ));
            match self.inner.store.backup_into(&bak).await {
                Ok(ver) => (Some(bak), Some(ver)),
                Err(err) => {
                    let err = anyhow::anyhow!("DB backup failed before update: {err}");
                    tracing::warn!(%err, "online DB backup failed; aborting update safely");
                    let _ = std::fs::remove_file(&snap_path);
                    let _ = std::fs::remove_dir_all(&work_dir);
                    self.inner.runtime.resume_and_wake_after_update().await;
                    self.fail_update(&err);
                    return Err(err);
                }
            }
        } else {
            (None, None)
        };

        self.set_phase(UpdatePhase::Swapping, None, None);
        let bin_path = match swap::resolve_target_exe() {
            Ok(path) => path,
            Err(err) => {
                let _ = std::fs::remove_file(&snap_path);
                let _ = std::fs::remove_dir_all(&work_dir);
                self.inner.runtime.resume_and_wake_after_update().await;
                self.fail_update(&err);
                return Err(err);
            }
        };
        let web_dist_target = self
            .inner
            .web_dist_override
            .clone()
            .or_else(crate::paths::discover_web_dist);
        let backups = match swap::atomic_swap(&bin_path, web_dist_target.as_deref(), &staged, &ts) {
            Ok(b) => b,
            Err(err) => {
                let _ = std::fs::remove_file(&snap_path);
                let _ = std::fs::remove_dir_all(&work_dir);
                self.inner.runtime.resume_and_wake_after_update().await;
                self.fail_update(&err);
                return Err(err);
            }
        };

        // Mark snapshotted active sessions as planned update interruption and preserve permissions.
        self.inner
            .runtime
            .mark_sessions_updating(&runtime_snap)
            .await;
        self.inner.permissions.clear_for_update();

        let state_file = self.state_file();
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.phase = UpdatePhase::Restarting;
            st.bin_path = Some(bin_path);
            st.bin_backup_path = Some(backups.bin_backup.clone());
            st.web_dist_path = web_dist_target;
            st.web_dist_backup_path = backups.web_dist_backup;
            st.web_dist_updated = backups.web_dist_updated;
            st.db_path.clone_from(&self.inner.db_path);
            st.db_backup_path = db_backup_path;
            st.pre_update_user_version = pre_user_ver;
            st.resume_snapshot_path = Some(snap_path);
            st.expected_port = Some(self.inner.port);
            st.hostname = Some(self.inner.hostname.clone());
            st.server_args.clone_from(&self.inner.server_args);
            st.supervised = self.inner.supervised;
            st.old_pid = Some(std::process::id());
            st.new_pid = None;
            st.watchdog_pid = None;
            self.persist_state(&st);
        }

        match watchdog::spawn_watchdog(&backups.bin_backup, &state_file) {
            Ok(pid) => {
                let mut st = self.inner.state.lock().expect("update state");
                st.watchdog_pid = Some(pid);
                self.persist_state(&st);
            }
            Err(err) => {
                tracing::error!(
                    %err,
                    "could not spawn update-watchdog; post-boot self-health check will handle rollback in-process"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&work_dir);

        self.emit(
            "update.phase",
            json!({
                "id": update_id,
                "phase": "restarting",
                "targetVersion": release.version,
            }),
        );
        self.inner
            .restart
            .request_update_restart(Duration::from_millis(500));
        Ok(UpdateAccepted {
            update_id,
            phase: "restarting".to_owned(),
            target_version: Some(release.version),
        })
    }

    async fn execute_rollback(&self, _req: UpdateRollbackRequest) -> Result<UpdateAccepted> {
        let _guard = self.inner.op_lock.lock().await;
        let current = self.inner.state.lock().expect("update state").clone();
        if current.bin_backup_path.is_none() {
            bail!("no previous backup available to roll back");
        }
        let update_id = current
            .update_id
            .clone()
            .unwrap_or_else(|| format!("upd_rb_{}", escape_types::EventId::new().as_str()));
        swap::restore_from_backups(&current, false)?;
        {
            let mut st = self.inner.state.lock().expect("update state");
            st.phase = UpdatePhase::RollingBack;
            st.rollback_reason = Some("manual rollback requested".to_owned());
            self.persist_state(&st);
        }
        self.inner
            .restart
            .request_update_restart(Duration::from_millis(500));
        Ok(UpdateAccepted {
            update_id,
            phase: "rolling_back".to_owned(),
            target_version: current.from_version,
        })
    }
}

impl UpdateController for UpdateService {
    fn status(&self) -> BoxFuture<'static, Value> {
        let st = self.inner.state.lock().expect("update state").clone();
        let cfg = self.updates_config();
        Box::pin(async move {
            json!({
                "currentVersion": CURRENT_VERSION,
                "phase": st.phase.as_str(),
                "updateID": st.update_id,
                "latestAvailable": st.latest_available,
                "releaseUrl": st.release_url,
                "lastCheckedAt": st.last_checked_ms,
                "downloadedBytes": st.downloaded_bytes,
                "totalBytes": st.total_bytes,
                "lastError": st.last_error,
                "rollbackReason": st.rollback_reason,
                "quarantinedVersions": st.quarantined_versions,
                "config": cfg,
            })
        })
    }

    fn check(&self) -> BoxFuture<'static, Result<Value, String>> {
        let this = self.clone();
        Box::pin(async move { this.check_inner().await.map_err(|e| format!("{e:#}")) })
    }

    fn apply(&self, req: UpdateApplyRequest) -> BoxFuture<'static, Result<UpdateAccepted, String>> {
        let this = self.clone();
        Box::pin(async move { this.execute_apply(req).await.map_err(|e| format!("{e:#}")) })
    }

    fn rollback(
        &self,
        req: UpdateRollbackRequest,
    ) -> BoxFuture<'static, Result<UpdateAccepted, String>> {
        let this = self.clone();
        Box::pin(async move {
            this.execute_rollback(req)
                .await
                .map_err(|e| format!("{e:#}"))
        })
    }

    fn unquarantine(&self, version: String) -> BoxFuture<'static, Result<Value, String>> {
        let this = self.clone();
        Box::pin(async move {
            let removed = {
                let mut st = this.inner.state.lock().expect("update state");
                let changed = st.unquarantine(&version);
                this.persist_state(&st);
                changed
            };
            Ok(json!({ "version": version, "removed": removed }))
        })
    }
}

/// Entrypoint for `escape-agent update-watchdog --state <path>`.
pub(crate) fn run_watchdog_cli(state_file: &Path) -> Result<()> {
    watchdog::run_watchdog(state_file)
}

/// Entrypoint for `escape-agent update <command>`.
pub(crate) async fn run_cli(command: UpdateCommand) -> Result<()> {
    let data_dir = crate::paths::data_dir_with(
        |k| std::env::var_os(k),
        &std::env::temp_dir(),
        cfg!(windows),
    );
    match command {
        UpdateCommand::Status => {
            let st = load_state(&data_dir);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "currentVersion": CURRENT_VERSION,
                    "phase": st.phase.as_str(),
                    "latestAvailable": st.latest_available,
                    "lastCheckedAt": st.last_checked_ms,
                    "quarantinedVersions": st.quarantined_versions,
                    "lastError": st.last_error,
                }))?
            );
            Ok(())
        }
        UpdateCommand::Check => {
            let client = github::build_api_client()?;
            let st = load_state(&data_dir);
            let token = std::env::var("ESCAPE_GITHUB_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty());
            match github::check_latest_release(
                &client,
                github::DEFAULT_GITHUB_API_BASE,
                escape_config::UpdateChannel::Stable,
                st.etag.as_deref(),
                token.as_deref(),
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .await?
            {
                github::CheckResult::NotModified { .. } => {
                    println!("up to date (304 Not Modified, current {CURRENT_VERSION})");
                }
                github::CheckResult::Release(info) => {
                    let newer = github::is_newer(&info.version, CURRENT_VERSION);
                    println!(
                        "current={CURRENT_VERSION} latest={} update_available={newer} url={}",
                        info.version, info.html_url
                    );
                }
            }
            Ok(())
        }
        UpdateCommand::Apply {
            version,
            force,
            url,
            port,
        } => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?;
            let base = url.unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
            let mut req = client
                .post(format!("{}/api/update/apply", base.trim_end_matches('/')))
                .json(&json!({ "version": version, "force": force }));
            if let Ok(pw) = std::env::var("ESCAPE_PASSWORD")
                .or_else(|_| std::env::var("ESCAPE_SERVER_PASSWORD"))
                && !pw.is_empty()
            {
                req = req.basic_auth("opencode", Some(pw));
            }
            let resp = req.send().await.context("send /api/update/apply")?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                bail!("/api/update/apply returned HTTP {status}: {text}");
            }
            println!("{text}");
            Ok(())
        }
        UpdateCommand::Rollback => {
            let st = load_state(&data_dir);
            swap::restore_from_backups(&st, false)?;
            println!("rolled back binary/UI from backup");
            Ok(())
        }
        UpdateCommand::Unquarantine { version } => {
            let mut st = load_state(&data_dir);
            let removed = st.unquarantine(&version);
            save_json(&state_path(&data_dir), &st)?;
            println!("unquarantine {version}: removed={removed}");
            Ok(())
        }
    }
}
