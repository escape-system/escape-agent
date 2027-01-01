

impl UpdateService {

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
}
