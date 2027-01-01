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
}
