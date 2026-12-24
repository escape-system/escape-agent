//! [`AutomationService`]: CRUD, validation, event publication, and scheduler loop.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use escape_config::{ConfigService, Effect as ConfigEffect, PermissionRule};
use escape_jobs::{
    JobService, format_iso_in_tz, next_cron_after_tz, next_every_due_ms, parse_automation_time_ms,
    parse_duration_ms, resolve_timezone,
};
use escape_store::{AutomationRow, AutomationSettle, AutomationUpdate, NewAutomation, Store};
use escape_types::payload::{AutomationFired, AutomationUpdated, EventPayload};
use escape_types::{
    AutomationAction, AutomationActionInput, AutomationCreateInput, AutomationId, AutomationInfo,
    AutomationOutcome, AutomationPatchInput, AutomationRunCause, AutomationRunRecord,
    AutomationStatus, AutomationTarget, AutomationTrigger, EventEnvelope, EventLocation, MessageId,
    ProjectId, SessionId, SessionInfo, SessionTarget, SubagentTarget, now_millis,
    project_id_from_directory,
};
use futures_util::stream::{self, StreamExt};
use serde_json::{Map, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::capability::RuleView;
use crate::runtime::{EventSink, Runtime};

use super::error::AutomationError;
use super::{MAX_SLEEP_MS, MIN_PROMPT_INTERVAL_MS, TICK_CONCURRENCY, runner};

/// Maximum due automations claimed per scheduler poll.
const DUE_BATCH_LIMIT: usize = 16;
/// Brief pause after an immediate batch when an unsettled due row stays overdue.
const OVERDUE_BACKOFF_MS: u64 = 100;

/// Durable automation service coordinating CRUD, execution, and scheduling.
///
/// Cloning is cheap and shares the scheduler doorbell and inflight run table.
#[derive(Clone)]
pub struct AutomationService {
    pub(super) inner: Arc<AutomationInner>,
}

impl std::fmt::Debug for AutomationService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AutomationService")
            .field("inflight", &self.inflight_count())
            .finish_non_exhaustive()
    }
}

pub(super) struct AutomationInner {
    pub(super) store: Store,
    pub(super) config: Arc<ConfigService>,
    pub(super) runtime: Runtime,
    jobs: Mutex<Option<Arc<JobService>>>,
    sink: Mutex<Option<Arc<dyn EventSink>>>,
    doorbell: Arc<Notify>,
    inflight: Mutex<HashMap<String, usize>>,
    shutdown: Mutex<Option<CancellationToken>>,
}

/// RAII guard decrementing an automation's inflight run count on completion or drop.
pub(super) struct InflightGuard {
    service: AutomationService,
    id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut map = self
            .service
            .inner
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.id);
            }
        }
    }
}

impl AutomationService {
    /// Creates a new service sharing `store`, `config`, and `runtime`.
    ///
    /// By default shell jobs dispatch through `runtime.jobs()` and SSE events
    /// publish through `runtime`'s configured `EventSink`; hosts may override
    /// either via [`Self::with_jobs`] or [`Self::with_sink`].
    #[must_use]
    pub fn new(store: Store, config: Arc<ConfigService>, runtime: Runtime) -> Self {
        Self {
            inner: Arc::new(AutomationInner {
                store,
                config,
                runtime,
                jobs: Mutex::new(None),
                sink: Mutex::new(None),
                doorbell: Arc::new(Notify::new()),
                inflight: Mutex::new(HashMap::new()),
                shutdown: Mutex::new(None),
            }),
        }
    }

    /// Overrides the [`JobService`] used to dispatch shell automations.
    #[must_use]
    pub fn with_jobs(self, jobs: Arc<JobService>) -> Self {
        self.set_jobs(jobs);
        self
    }

    /// Sets or replaces the [`JobService`] after construction.
    pub fn set_jobs(&self, jobs: Arc<JobService>) {
        *self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(jobs);
    }

    /// Overrides the [`EventSink`] used to publish `automation.*` SSE events.
    #[must_use]
    pub fn with_sink(self, sink: Arc<dyn EventSink>) -> Self {
        *self
            .inner
            .sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
        self
    }

    /// Returns whether automations are enabled in configuration.
    ///
    /// Note: [`ConfigService`] currently holds a single merged snapshot for the
    /// global + launch directory (`merged_arc()`), rather than evaluating
    /// arbitrary per-directory config overrides. `_directory` is accepted for
    /// forward compatibility.
    #[must_use]
    pub fn enabled(&self, _directory: &str) -> bool {
        self.inner
            .config
            .merged_arc()
            .get("automations")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// Returns the validated default timezone from config, falling back to the
    /// system IANA timezone or `"UTC"`.
    #[must_use]
    pub fn default_timezone(&self) -> String {
        let merged = self.inner.config.merged_arc();
        let configured = merged.get("timezone").and_then(Value::as_str);
        resolve_timezone(configured)
            .unwrap_or_else(|_| resolve_timezone(None).unwrap_or_else(|_| "UTC".to_owned()))
    }

    /// Wakes the background scheduler loop immediately.
    pub fn wake(&self) {
        self.inner.doorbell.notify_one();
    }

    pub(super) fn shutdown_token(&self) -> Option<CancellationToken> {
        self.inner
            .shutdown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn is_shutting_down(&self) -> bool {
        self.shutdown_token()
            .is_some_and(|token| token.is_cancelled())
    }

    /// Returns the resolved [`JobService`] (explicit override else `runtime.jobs()`).
    pub(super) fn job_service(&self) -> Option<Arc<JobService>> {
        self.inner
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| self.inner.runtime.jobs())
    }

    pub(super) fn begin_inflight(&self, id: &AutomationId) -> InflightGuard {
        let key = id.as_str().to_owned();
        let mut map = self
            .inner
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *map.entry(key.clone()).or_insert(0) += 1;
        InflightGuard {
            service: self.clone(),
            id: key,
        }
    }

    pub(super) fn is_running(&self, id: &AutomationId) -> bool {
        let map = self
            .inner
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(id.as_str()).is_some_and(|count| *count > 0)
    }

    fn inflight_count(&self) -> usize {
        self.inner
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .sum()
    }

    pub(super) fn to_info(&self, row: &AutomationRow) -> AutomationInfo {
        row.to_info(self.is_running(&row.id).then_some(true))
    }

    pub(super) fn publish_event<P: EventPayload>(&self, directory: &str, payload: &P) {
        let custom = self
            .inner
            .sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(sink) = custom {
            let mut envelope = EventEnvelope::now(P::TYPE, payload.data());
            envelope.location = Some(EventLocation {
                directory: directory.to_owned(),
            });
            sink.publish(envelope);
        } else {
            self.inner.runtime.publish_ephemeral(directory, payload);
        }
    }

    pub(super) fn emit_updated(&self, row: &AutomationRow, action: &str) {
        self.publish_event(
            &row.directory,
            &AutomationUpdated {
                action: action.to_owned(),
                automation_id: row.id.clone(),
                info: Some(self.to_info(row)),
            },
        );
    }

    pub(super) fn emit_deleted(&self, directory: &str, id: &AutomationId) {
        self.publish_event(
            directory,
            &AutomationUpdated {
                action: "deleted".to_owned(),
                automation_id: id.clone(),
                info: None,
            },
        );
    }

    pub(super) fn emit_fired(
        &self,
        row: &AutomationRow,
        outcome: AutomationOutcome,
        run_count: u64,
        session_id: Option<SessionId>,
        message_id: Option<MessageId>,
        job_id: Option<String>,
    ) {
        self.publish_event(
            &row.directory,
            &AutomationFired {
                automation_id: row.id.clone(),
                name: row.name.clone(),
                outcome,
                run_count,
                session_id,
                message_id,
                job_id,
            },
        );
    }

    /// Creates and persists a new automation, validates trigger/action, and wakes
    /// the scheduler loop.
    pub async fn create(
        &self,
        input: AutomationCreateInput,
        caller_agent: Option<&str>,
    ) -> Result<AutomationInfo, AutomationError> {
        let now_ms = now_millis();
        let name = validate_name(&input.name)?;
        let creator_session = match input.session_id.as_ref() {
            Some(sid) => Some(self.load_session_info(sid.as_str()).await?),
            None => None,
        };
        let (directory, project_id) = if let Some(info) = &creator_session {
            (info.location.directory.clone(), info.project_id.clone())
        } else {
            let dir = resolve_directory(input.directory.as_deref())?;
            let pid = project_id_from_directory(&dir);
            (dir, pid)
        };
        if !self.enabled(&directory) {
            return Err(AutomationError::Disabled);
        }
        let tz = resolve_trigger_tz(&input.trigger, None, || self.default_timezone())?;
        let expires_at = validate_expires(input.expires.as_deref(), &tz, now_ms)?;
        let (trigger, next_due_at) = validate_and_schedule_trigger(&input.trigger, &tz, now_ms)?;
        let action = self
            .validate_action(
                input.action,
                &project_id,
                input.session_id.as_ref(),
                creator_session.as_ref(),
                caller_agent,
            )
            .await?;

        let row = self
            .inner
            .store
            .create_automation(NewAutomation {
                id: None,
                project_id,
                session_id: input.session_id,
                directory,
                name,
                trigger,
                tz,
                action,
                status: AutomationStatus::Active,
                next_due_at: Some(next_due_at),
                expires_at,
                state: None,
                event_position: None,
                time_created: now_ms,
            })
            .await?;
        self.emit_updated(&row, "created");
        self.wake();
        Ok(self.to_info(&row))
    }

    /// Lists automations filtered optionally by project, session, or directory.
    pub async fn list(
        &self,
        project_id: Option<&ProjectId>,
        session_id: Option<&SessionId>,
        directory: Option<&str>,
    ) -> Result<Vec<AutomationInfo>, AutomationError> {
        let rows = self
            .inner
            .store
            .list_automations(project_id, session_id, directory)
            .await?;
        Ok(rows.iter().map(|row| self.to_info(row)).collect())
    }

    /// Loads one automation, optionally scoped to `project_id`.
    pub async fn get(
        &self,
        id: &AutomationId,
        project_id: Option<&ProjectId>,
    ) -> Result<AutomationInfo, AutomationError> {
        let row = self.load_row(id, project_id).await?;
        Ok(self.to_info(&row))
    }

    /// Lists run history newest first for an existing automation.
    pub async fn runs(
        &self,
        id: &AutomationId,
        limit: usize,
    ) -> Result<Vec<AutomationRunRecord>, AutomationError> {
        let _ = self.load_row(id, None).await?;
        Ok(self.inner.store.list_automation_runs(id, limit).await?)
    }

    /// Edits name, trigger, action, and/or expiry on an existing automation.
    pub async fn patch(
        &self,
        id: &AutomationId,
        patch: AutomationPatchInput,
    ) -> Result<AutomationInfo, AutomationError> {
        let now_ms = now_millis();
        let existing = self.load_row(id, None).await?;
        if patch.clear_expires && patch.expires.is_some() {
            return Err(AutomationError::InvalidRequest(
                "cannot combine `expires` with `clearExpires: true`".to_owned(),
            ));
        }

        let name = patch.name.as_deref().map(validate_name).transpose()?;
        let (tz, trigger, next_due_at) = match patch.trigger {
            Some(ref raw_trigger) => {
                let tz = resolve_trigger_tz(raw_trigger, Some(&existing.tz), || {
                    self.default_timezone()
                })?;
                let (normalized, due) = validate_and_schedule_trigger(raw_trigger, &tz, now_ms)?;
                let next_due = if existing.status == AutomationStatus::Active {
                    Some(Some(due))
                } else {
                    None
                };
                (tz, Some(normalized), next_due)
            }
            None => (existing.tz.clone(), None, None),
        };

        let expires_at = if patch.clear_expires {
            Some(None)
        } else if let Some(ref raw_exp) = patch.expires {
            Some(validate_expires(Some(raw_exp.as_str()), &tz, now_ms)?)
        } else {
            None
        };

        let action_changed = patch.action.is_some();
        let action = match patch.action {
            Some(raw_action) => {
                let creator = match existing.session_id.as_ref() {
                    Some(sid) => self
                        .inner
                        .store
                        .get_session(sid.as_str())
                        .await?
                        .and_then(|value| serde_json::from_value::<SessionInfo>(value).ok()),
                    None => None,
                };
                Some(
                    self.validate_action(
                        raw_action,
                        &existing.project_id,
                        existing.session_id.as_ref(),
                        creator.as_ref(),
                        None,
                    )
                    .await?,
                )
            }
            None => None,
        };

        let reset_retry_at = (patch.trigger.is_some() || action_changed).then_some(None);
        let updated = self
            .inner
            .store
            .update_automation(
                id,
                AutomationUpdate {
                    name,
                    trigger,
                    tz: Some(tz),
                    action,
                    expires_at,
                    next_due_at,
                    status: None,
                    retry_at: reset_retry_at,
                    failures: None,
                },
                now_ms,
            )
            .await?
            .ok_or_else(|| AutomationError::NotFound(id.as_str().to_owned()))?;
        self.emit_updated(&updated, "updated");
        self.wake();
        Ok(self.to_info(&updated))
    }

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

fn resolve_trigger_tz<F>(
    trigger: &AutomationTrigger,
    existing_tz: Option<&str>,
    default_fn: F,
) -> Result<String, AutomationError>
where
    F: FnOnce() -> String,
{
    if trigger.is_event() {
        return Err(AutomationError::InvalidRequest(
            "MCP event watch delivery is not supported yet".to_owned(),
        ));
    }
    match trigger.tz().map(str::trim).filter(|s| !s.is_empty()) {
        Some(tz) => resolve_timezone(Some(tz))
            .map_err(|err| AutomationError::InvalidRequest(err.to_string())),
        None => Ok(existing_tz.map_or_else(default_fn, str::to_owned)),
    }
}

fn validate_expires(
    raw: Option<&str>,
    tz: &str,
    now_ms: i64,
) -> Result<Option<i64>, AutomationError> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    parse_automation_time_ms(text, tz, now_ms)
        .map(Some)
        .map_err(|err| AutomationError::InvalidRequest(err.to_string()))
}

fn validate_and_schedule_trigger(
    trigger: &AutomationTrigger,
    tz: &str,
    now_ms: i64,
) -> Result<(AutomationTrigger, i64), AutomationError> {
    match trigger {
        AutomationTrigger::At { at, .. } => {
            let trimmed = at.trim();
            let due_ms = parse_automation_time_ms(trimmed, tz, now_ms)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            let frozen = if is_relative_in_expr(trimmed) {
                format_iso_in_tz(due_ms, "UTC")
            } else {
                trimmed.to_owned()
            };
            Ok((
                AutomationTrigger::At {
                    at: frozen,
                    tz: Some(tz.to_owned()),
                },
                due_ms,
            ))
        }
        AutomationTrigger::Every { every, .. } => {
            let trimmed = every.trim();
            let interval_ms = parse_duration_ms(trimmed)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            if interval_ms < MIN_PROMPT_INTERVAL_MS {
                return Err(AutomationError::InvalidRequest(format!(
                    "`every` interval must be at least {} seconds",
                    MIN_PROMPT_INTERVAL_MS / 1_000
                )));
            }
            let interval_i64 = i64::try_from(interval_ms).map_err(|_| {
                AutomationError::InvalidRequest("`every` interval overflows i64".to_owned())
            })?;
            let next_due = now_ms.checked_add(interval_i64).ok_or_else(|| {
                AutomationError::InvalidRequest("`every` next due time overflows i64".to_owned())
            })?;
            Ok((
                AutomationTrigger::Every {
                    every: trimmed.to_owned(),
                    tz: Some(tz.to_owned()),
                },
                next_due,
            ))
        }
        AutomationTrigger::Cron { cron, .. } => {
            let trimmed = cron.trim();
            let next_due = next_cron_after_tz(trimmed, tz, now_ms)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            Ok((
                AutomationTrigger::Cron {
                    cron: trimmed.to_owned(),
                    tz: Some(tz.to_owned()),
                },
                next_due,
            ))
        }
        AutomationTrigger::Event { .. } => Err(AutomationError::InvalidRequest(
            "MCP event watch delivery is not supported yet".to_owned(),
        )),
    }
}

fn is_relative_in_expr(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() > 2
        && (bytes[0] == b'i' || bytes[0] == b'I')
        && (bytes[1] == b'n' || bytes[1] == b'N')
        && bytes[2].is_ascii_whitespace()
}

fn parse_session_rules(session: Option<&SessionInfo>) -> Vec<PermissionRule> {
    let Some(info) = session else {
        return Vec::new();
    };
    let Some(perms) = info.permissions.as_ref() else {
        return Vec::new();
    };
    perms
        .iter()
        .map(|rule| PermissionRule {
            action: rule.action.clone(),
            resource: rule.resource.clone(),
            effect: match rule.effect {
                escape_types::Effect::Allow => ConfigEffect::Allow,
                escape_types::Effect::Ask => ConfigEffect::Ask,
                escape_types::Effect::Deny => ConfigEffect::Deny,
            },
        })
        .collect()
}
