

impl UpdateService {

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
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
                    let _ = tokio::fs::remove_file(&snap_path).await;
                    let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
                let _ = tokio::fs::remove_file(&snap_path).await;
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
                let _ = tokio::fs::remove_file(&snap_path).await;
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
        let _ = tokio::fs::remove_dir_all(&work_dir).await;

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
