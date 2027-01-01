

impl AutomationService {

    /// Pauses an active automation (idempotent when already paused or done).
    pub async fn pause(&self, id: &AutomationId) -> Result<AutomationInfo, AutomationError> {
        let existing = self.load_row(id, None).await?;
        if existing.status != AutomationStatus::Active {
            return Ok(self.to_info(&existing));
        }
        let updated = self
            .inner
            .store
            .update_automation(
                id,
                AutomationUpdate {
                    status: Some(AutomationStatus::Paused),
                    next_due_at: Some(None),
                    retry_at: Some(None),
                    ..AutomationUpdate::default()
                },
                now_millis(),
            )
            .await?
            .ok_or_else(|| AutomationError::NotFound(id.as_str().to_owned()))?;
        self.emit_updated(&updated, "paused");
        self.wake();
        Ok(self.to_info(&updated))
    }

    /// Resumes a paused automation, resetting failures and backoff.
    ///
    /// - Already-active automations return idempotently.
    /// - Completed (`done`) automations fail with [`AutomationError::InvalidRequest`].
    /// - Expired paused automations transition to `done` with outcome `expired`.
    /// - Missed one-shot `at` triggers keep their past due instant so they fire once.
    /// - Repeating `every`/`cron` triggers jump to the next future slot.
    pub async fn resume(&self, id: &AutomationId) -> Result<AutomationInfo, AutomationError> {
        let now_ms = now_millis();
        let existing = self.load_row(id, None).await?;
        match existing.status {
            AutomationStatus::Active => return Ok(self.to_info(&existing)),
            AutomationStatus::Done => {
                return Err(AutomationError::InvalidRequest(
                    "cannot resume a completed automation".to_owned(),
                ));
            }
            AutomationStatus::Paused => {}
        }

        if existing.expires_at.is_some_and(|exp| now_ms >= exp) {
            return self.expire_paused_row(id, &existing, now_ms).await;
        }

        let next_due = compute_resume_due(&existing, now_ms)?;
        let updated = self
            .inner
            .store
            .update_automation(
                id,
                AutomationUpdate {
                    status: Some(AutomationStatus::Active),
                    next_due_at: Some(Some(next_due)),
                    retry_at: Some(None),
                    failures: Some(0),
                    ..AutomationUpdate::default()
                },
                now_ms,
            )
            .await?
            .ok_or_else(|| AutomationError::NotFound(id.as_str().to_owned()))?;
        self.emit_updated(&updated, "resumed");
        self.wake();
        Ok(self.to_info(&updated))
    }

    async fn expire_paused_row(
        &self,
        id: &AutomationId,
        existing: &AutomationRow,
        now_ms: i64,
    ) -> Result<AutomationInfo, AutomationError> {
        let output = "Automation expired".to_owned();
        let settled = self
            .inner
            .store
            .settle_automation(
                id,
                existing.run_count,
                true,
                AutomationSettle {
                    status: AutomationStatus::Done,
                    next_due_at: None,
                    run_count: existing.run_count,
                    failures: 0,
                    last_run_at: Some(now_ms),
                    last_message_id: existing.last_message_id.clone(),
                    last_outcome: Some(AutomationOutcome::Expired),
                    last_output: Some(output.clone()),
                    retry_at: None,
                    state: existing.state.clone(),
                    time_updated: now_ms,
                },
            )
            .await?;
        if settled {
            runner::record_run_quietly(
                self,
                AutomationRunRecord {
                    id: runner::new_run_id(),
                    automation_id: existing.id.clone(),
                    cause: AutomationRunCause::Resume,
                    started_at: now_ms,
                    finished_at: Some(now_ms),
                    duration_ms: Some(0),
                    outcome: AutomationOutcome::Expired,
                    output: Some(output),
                    session_id: None,
                    message_id: None,
                    job_id: None,
                },
            )
            .await;
            self.emit_fired(
                existing,
                AutomationOutcome::Expired,
                existing.run_count,
                None,
                None,
                None,
            );
        }
        let fresh = self.load_row(id, None).await?;
        self.emit_updated(&fresh, "resumed");
        self.wake();
        Ok(self.to_info(&fresh))
    }

    /// Executes an active non-event automation immediately without shifting its
    /// scheduled `next_due_at`.
    pub async fn run_now(&self, id: &AutomationId) -> Result<AutomationInfo, AutomationError> {
        let row = self.load_row(id, None).await?;
        if row.status != AutomationStatus::Active {
            return Err(AutomationError::InvalidRequest(format!(
                "cannot run automation in status {:?}",
                row.status.as_str()
            )));
        }
        if row.trigger.is_event() {
            return Err(AutomationError::InvalidRequest(
                "MCP event watch delivery is not supported yet".to_owned(),
            ));
        }
        if !self.enabled(&row.directory) {
            return Err(AutomationError::Disabled);
        }
        runner::execute_automation(self, row, AutomationRunCause::Manual, true, now_millis())
            .await?;
        let fresh = self.load_row(id, None).await?;
        Ok(self.to_info(&fresh))
    }

    /// Deletes an automation and cascades its run history.
    pub async fn remove(&self, id: &AutomationId) -> Result<(), AutomationError> {
        let existing = self.load_row(id, None).await?;
        let deleted = self.inner.store.delete_automation(id).await?;
        if !deleted {
            return Err(AutomationError::NotFound(id.as_str().to_owned()));
        }
        self.emit_deleted(&existing.directory, id);
        self.wake();
        Ok(())
    }

    /// Executes one scheduler poll cycle, returning the number of due rows claimed.
    pub async fn tick_once(&self) -> usize {
        let now_ms = now_millis();
        let due = match self
            .inner
            .store
            .due_automations(now_ms, DUE_BATCH_LIMIT)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(error = %error, "failed to load due automations");
                return 0;
            }
        };
        let count = due.len();
        if count == 0 {
            return 0;
        }
        let service = self.clone();
        stream::iter(due)
            .for_each_concurrent(TICK_CONCURRENCY, move |row| {
                let service = service.clone();
                async move {
                    if let Err(error) = runner::execute_automation(
                        &service,
                        row,
                        AutomationRunCause::Scheduled,
                        false,
                        now_millis(),
                    )
                    .await
                    {
                        tracing::warn!(error = %error, "automation tick execution failed");
                    }
                }
            })
            .await;
        count
    }

    /// Runs the background scheduler loop until `shutdown` is cancelled.
    ///
    /// On startup, re-wakes every session holding an undelivered inbox item
    /// referenced by `automation.last_message_id` (including `done` one-shots).
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        *self
            .inner
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shutdown.clone());
        self.rewake_pending_sessions().await;
        super::shell::recover_inflight_shell_automations(&self).await;
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let _executed = self.tick_once().await;
            let now_ms = now_millis();
            let sleep_ms = match self.inner.store.next_automation_due_at(now_ms).await {
                Ok(Some(next)) if next <= now_ms => OVERDUE_BACKOFF_MS,
                Ok(Some(next)) => u64::try_from(next.saturating_sub(now_ms))
                    .unwrap_or(MAX_SLEEP_MS)
                    .min(MAX_SLEEP_MS),
                Ok(None) => MAX_SLEEP_MS,
                Err(error) => {
                    tracing::warn!(error = %error, "failed to query next automation due time");
                    MAX_SLEEP_MS
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = self.inner.doorbell.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
            }
        }
    }

    async fn rewake_pending_sessions(&self) {
        let sessions = match self.inner.store.pending_automation_rewake_sessions().await {
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(error = %error, "failed to query pending automation rewake sessions");
                return;
            }
        };
        for sid in sessions {
            if let Err(error) = self.inner.runtime.notify(sid.as_str()).await {
                tracing::warn!(
                    session = %sid,
                    error = %error,
                    "failed to re-wake session with pending automation prompt"
                );
            }
        }
    }

    pub(super) async fn load_row(
        &self,
        id: &AutomationId,
        project_id: Option<&ProjectId>,
    ) -> Result<AutomationRow, AutomationError> {
        let row = self
            .inner
            .store
            .get_automation(id)
            .await?
            .ok_or_else(|| AutomationError::NotFound(id.as_str().to_owned()))?;
        if let Some(pid) = project_id
            && &row.project_id != pid
        {
            return Err(AutomationError::NotFound(id.as_str().to_owned()));
        }
        Ok(row)
    }

    pub(super) async fn load_session_info(
        &self,
        session_id: &str,
    ) -> Result<SessionInfo, AutomationError> {
        let value = self
            .inner
            .store
            .get_session(session_id)
            .await?
            .ok_or_else(|| AutomationError::SessionNotFound(session_id.to_owned()))?;
        serde_json::from_value(value).map_err(|error| {
            AutomationError::Internal(format!("invalid stored session {session_id}: {error}"))
        })
    }

    async fn validate_action(
        &self,
        action: AutomationActionInput,
        project_id: &ProjectId,
        creator_session_id: Option<&SessionId>,
        creator_session: Option<&SessionInfo>,
        caller_agent: Option<&str>,
    ) -> Result<AutomationAction, AutomationError> {
        match action {
            AutomationActionInput::Code { .. } => Err(AutomationError::InvalidRequest(
                "Code Mode automations are not supported yet".to_owned(),
            )),
            AutomationActionInput::Prompt { prompt, to } => {
                let prompt = prompt.trim().to_owned();
                if prompt.is_empty() {
                    return Err(AutomationError::InvalidRequest(
                        "prompt must not be empty".to_owned(),
                    ));
                }
                let target = if let Some(target) = to {
                    target
                } else {
                    let Some(creator) = creator_session_id else {
                        return Err(AutomationError::InvalidRequest(
                            "prompt target `to` is required when `sessionID` is omitted".to_owned(),
                        ));
                    };
                    AutomationTarget::Session(SessionTarget {
                        session: creator.clone(),
                    })
                };
                let resolved_target = match target {
                    AutomationTarget::Session(SessionTarget { session }) => {
                        let target_info = self.load_session_info(session.as_str()).await?;
                        if &target_info.project_id != project_id {
                            return Err(AutomationError::Forbidden(
                                "target session belongs to a different project".to_owned(),
                            ));
                        }
                        AutomationTarget::Session(SessionTarget { session })
                    }
                    AutomationTarget::Subagent(SubagentTarget { subagent, model }) => {
                        if creator_session_id.is_none() {
                            return Err(AutomationError::InvalidRequest(
                                "`sessionID` is required for subagent automation targets"
                                    .to_owned(),
                            ));
                        }
                        let trimmed = subagent.trim();
                        if trimmed.is_empty() {
                            return Err(AutomationError::InvalidRequest(
                                "subagent name must not be empty".to_owned(),
                            ));
                        }
                        let normalized = escape_config::normalize_agent_id(trimmed).to_owned();
                        let model = match model {
                            Some(raw) => {
                                let m = raw.trim();
                                if m.is_empty() {
                                    None
                                } else {
                                    if crate::prompt::model_ref(&Value::String(m.to_owned()))
                                        .is_none()
                                    {
                                        return Err(AutomationError::InvalidRequest(format!(
                                            "invalid model reference `{m}` (expected `provider/model`)"
                                        )));
                                    }
                                    Some(m.to_owned())
                                }
                            }
                            None => None,
                        };
                        AutomationTarget::Subagent(SubagentTarget {
                            subagent: normalized,
                            model,
                        })
                    }
                };
                Ok(AutomationAction::Prompt {
                    prompt,
                    to: resolved_target,
                })
            }
            AutomationActionInput::Shell { command } => {
                let trimmed = command.trim();
                if trimmed.is_empty() {
                    return Err(AutomationError::InvalidRequest(
                        "shell command must not be empty".to_owned(),
                    ));
                }
                self.check_shell_permission(trimmed, creator_session, caller_agent)?;
                Ok(AutomationAction::Shell {
                    command: trimmed.to_owned(),
                })
            }
        }
    }
}


impl AutomationService {

    fn check_shell_permission(
        &self,
        command: &str,
        creator_session: Option<&SessionInfo>,
        caller_agent: Option<&str>,
    ) -> Result<(), AutomationError> {
        let mut input = Map::new();
        input.insert("command".to_owned(), Value::String(command.to_owned()));
        if let Err(denial) =
            escape_tools::sandbox::pre_tool_use_secret_guard_denial("shell", &input)
        {
            return Err(AutomationError::Forbidden(denial.message));
        }
        if let Err(reason) = escape_tools::shell_guard::check_shell_command(command) {
            return Err(AutomationError::Forbidden(reason.to_owned()));
        }
        let default_agent = self.inner.config.default_agent();
        let raw_agent = caller_agent
            .or_else(|| creator_session.and_then(|s| s.agent.as_deref()))
            .unwrap_or(default_agent.as_str());
        let agent_id = escape_config::normalize_agent_id(raw_agent);
        let session_rules = parse_session_rules(creator_session);
        let view = RuleView::new(&self.inner.config, agent_id, &session_rules);
        if view.action_effect("shell", command) == ConfigEffect::Deny {
            return Err(AutomationError::Forbidden(format!(
                "permission denied for shell command: {command}"
            )));
        }
        Ok(())
    }
}


fn compute_resume_due(existing: &AutomationRow, now_ms: i64) -> Result<i64, AutomationError> {
    match &existing.trigger {
        AutomationTrigger::At { at, .. } => parse_automation_time_ms(at, &existing.tz, now_ms)
            .map_err(|err| AutomationError::InvalidRequest(err.to_string())),
        AutomationTrigger::Every { every, .. } => {
            let every_ms = parse_duration_ms(every)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            let every_i64 = i64::try_from(every_ms).map_err(|_| {
                AutomationError::InvalidRequest("interval overflows i64".to_owned())
            })?;
            let anchor = existing.last_run_at.unwrap_or(existing.time_created);
            Ok(next_every_due_ms(anchor, every_i64, now_ms))
        }
        AutomationTrigger::Cron { cron, .. } => next_cron_after_tz(cron, &existing.tz, now_ms)
            .map_err(|err| AutomationError::InvalidRequest(err.to_string())),
        AutomationTrigger::Event { .. } => Err(AutomationError::InvalidRequest(
            "MCP event watch delivery is not supported yet".to_owned(),
        )),
    }
}

fn validate_name(raw: &str) -> Result<String, AutomationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AutomationError::InvalidRequest(
            "automation name must not be empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn resolve_directory(raw: Option<&str>) -> Result<String, AutomationError> {
    if let Some(dir) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(dir.to_owned());
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|error| AutomationError::InvalidRequest(format!("directory is required: {error}")))
}
