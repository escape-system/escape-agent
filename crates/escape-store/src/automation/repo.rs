//! Automation CRUD, scheduling queries, optimistic settle and bounded run history.

use std::sync::LazyLock;

use escape_types::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationId, AutomationRunRecord, ProjectId, SessionId,
    bound_automation_output,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use super::model::{AutomationRow, AutomationSettle, AutomationUpdate, NewAutomation};
use super::row::{decode_automation_row, decode_automation_run_row};
use super::{AUTOMATION_COLUMNS, AUTOMATION_RUN_COLUMNS, DEFAULT_RUN_LIMIT, MAX_RUN_LIMIT};
use crate::db::{self, Store, in_tx};
use crate::error::StoreError;

static GET_AUTOMATION_SQL: LazyLock<String> =
    LazyLock::new(|| format!("SELECT {AUTOMATION_COLUMNS} FROM automation WHERE id = ?1"));
static DUE_AUTOMATIONS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {AUTOMATION_COLUMNS} FROM automation
         WHERE status = 'active'
           AND next_due_at IS NOT NULL
           AND next_due_at <= ?1
           AND (retry_at IS NULL OR retry_at <= ?1)
         ORDER BY next_due_at ASC, id ASC
         LIMIT ?2"
    )
});
static LIST_RUNS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {AUTOMATION_RUN_COLUMNS} FROM automation_run
         WHERE automation_id = ?1
         ORDER BY started_at DESC, id DESC
         LIMIT ?2"
    )
});

impl Store {
    /// Persists a new automation row and returns the stored record.
    pub async fn create_automation(&self, new: NewAutomation) -> Result<AutomationRow, StoreError> {
        ensure_non_empty(new.project_id.as_str(), "automation project_id")?;
        ensure_non_empty(&new.directory, "automation directory")?;
        ensure_non_empty(&new.name, "automation name")?;
        ensure_non_empty(&new.tz, "automation tz")?;

        let id = new
            .id
            .unwrap_or_else(|| AutomationId::from_wire(db::generate_id("aut_")));
        ensure_non_empty(id.as_str(), "automation id")?;
        let trigger_json = serde_json::to_string(&new.trigger)?;
        let action_json = serde_json::to_string(&new.action)?;
        let state_json = db::encode_json_opt(new.state.as_ref())?;
        let event_pos_json = new
            .event_position
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let id_str = id.as_str().to_owned();
        let project_id = new.project_id.as_str().to_owned();
        let session_id = new.session_id.as_ref().map(|sid| sid.as_str().to_owned());
        let directory = new.directory;
        let name = new.name;
        let tz = new.tz;
        let status = new.status.as_str();
        let next_due_at = new.next_due_at;
        let expires_at = new.expires_at;
        let time_created = new.time_created;

        self.write(move |connection| {
            in_tx(connection, |transaction| {
                transaction.execute(
                    "INSERT INTO automation (
                        id, project_id, session_id, directory, name, trigger_json, tz,
                        action_json, status, next_due_at, expires_at, run_count, failures,
                        state_json, event_position_json, time_created, time_updated
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, 0, ?12, ?13, ?14, ?14)",
                    params![
                        &id_str,
                        &project_id,
                        session_id.as_deref(),
                        &directory,
                        &name,
                        &trigger_json,
                        &tz,
                        &action_json,
                        status,
                        next_due_at,
                        expires_at,
                        state_json.as_deref(),
                        event_pos_json.as_deref(),
                        time_created,
                    ],
                )?;
                row_for(transaction, &id_str)?
                    .ok_or_else(|| StoreError::NotFound(format!("automation {id_str}")))
            })
        })
        .await
    }

    /// Loads one automation by id.
    pub async fn get_automation(
        &self,
        id: &AutomationId,
    ) -> Result<Option<AutomationRow>, StoreError> {
        let id = id.as_str().to_owned();
        self.read(move |connection| row_for(connection, &id)).await
    }

    /// Lists automations oldest first, optionally filtered by project, session, or directory.
    pub async fn list_automations(
        &self,
        project_id: Option<&ProjectId>,
        session_id: Option<&SessionId>,
        directory: Option<&str>,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let project_id = project_id.map(|id| id.as_str().to_owned());
        let session_id = session_id.map(|id| id.as_str().to_owned());
        let directory = directory.map(str::to_owned);
        self.read(move |connection| {
            let mut conditions = Vec::new();
            let mut values = Vec::new();
            if let Some(ref pid) = project_id {
                values.push(SqlValue::Text(pid.clone()));
                conditions.push(format!("project_id = ?{}", values.len()));
            }
            if let Some(ref sid) = session_id {
                values.push(SqlValue::Text(sid.clone()));
                conditions.push(format!("session_id = ?{}", values.len()));
            }
            if let Some(ref dir) = directory {
                values.push(SqlValue::Text(dir.clone()));
                conditions.push(format!("directory = ?{}", values.len()));
            }
            let sql = if conditions.is_empty() {
                format!(
                    "SELECT {AUTOMATION_COLUMNS} FROM automation
                     ORDER BY time_created ASC, id ASC"
                )
            } else {
                format!(
                    "SELECT {AUTOMATION_COLUMNS} FROM automation
                     WHERE {}
                     ORDER BY time_created ASC, id ASC",
                    conditions.join(" AND ")
                )
            };
            let mut statement = connection.prepare_cached(&sql)?;
            let mut rows = statement.query(params_from_iter(values.iter()))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(decode_automation_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Active timed automations eligible to fire at `now_ms`, earliest due first.
    ///
    /// Rows with a `retry_at` in the future are excluded until that backoff elapses.
    /// `limit` is capped at the store's read limit (200).
    pub async fn due_automations(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let cap = i64::try_from(limit.min(db::MAX_LIMIT)).unwrap_or(i64::MAX);
        self.read(move |connection| {
            let mut statement = connection.prepare_cached(&DUE_AUTOMATIONS_SQL)?;
            let mut rows = statement.query(params![now_ms, cap])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(decode_automation_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Earliest effective wake timestamp among active timed automations.
    ///
    /// For each row, the effective wake instant is `MAX(next_due_at, retry_at)`
    /// when `retry_at` is set, or `next_due_at` otherwise. Overdue rows return
    /// their original effective timestamp (`<= now_ms`) so the scheduler clamps
    /// its sleep delay to zero.
    pub async fn next_automation_due_at(&self, _now_ms: i64) -> Result<Option<i64>, StoreError> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT MIN(MAX(next_due_at, COALESCE(retry_at, next_due_at)))
                 FROM automation
                 WHERE status = 'active'
                   AND next_due_at IS NOT NULL",
            )?;
            let next: Option<i64> = statement.query_row([], |row| row.get(0))?;
            Ok(next)
        })
        .await
    }

    /// Distinct target sessions that still hold an undelivered `session_inbox`
    /// item referenced by `automation.last_message_id`.
    ///
    /// Includes paused and done automations because a one-shot automation marks
    /// itself `done` when enqueuing its prompt and still needs its target woken
    /// after a restart.
    pub async fn pending_automation_rewake_sessions(&self) -> Result<Vec<SessionId>, StoreError> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT DISTINCT i.session_id
                 FROM automation a
                 JOIN session_inbox i ON i.id = a.last_message_id
                 WHERE a.last_message_id IS NOT NULL
                 ORDER BY i.session_id ASC",
            )?;
            let mut rows = statement.query([])?;
            let mut sessions = Vec::new();
            while let Some(row) = rows.next()? {
                let sid: String = row.get(0)?;
                sessions.push(SessionId::from_wire(sid));
            }
            Ok(sessions)
        })
        .await
    }

    /// Applies a partial edit patch to an automation and returns the updated row.
    ///
    /// Returns `None` when no automation has `id`.
    pub async fn update_automation(
        &self,
        id: &AutomationId,
        patch: AutomationUpdate,
        now_ms: i64,
    ) -> Result<Option<AutomationRow>, StoreError> {
        if let Some(ref name) = patch.name {
            ensure_non_empty(name, "automation name")?;
        }
        if let Some(ref tz) = patch.tz {
            ensure_non_empty(tz, "automation tz")?;
        }
        let failures_i64 = patch
            .failures
            .map(|v| to_i64(v, "automation failures"))
            .transpose()?;
        let trigger_json = patch
            .trigger
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let action_json = patch
            .action
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let id = id.as_str().to_owned();

        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let Some(existing) = row_for(transaction, &id)? else {
                    return Ok(None);
                };
                let name = patch.name.unwrap_or(existing.name);
                let tz = patch.tz.unwrap_or(existing.tz);
                let trigger_json = match trigger_json {
                    Some(json) => json,
                    None => serde_json::to_string(&existing.trigger)?,
                };
                let action_json = match action_json {
                    Some(json) => json,
                    None => serde_json::to_string(&existing.action)?,
                };
                let expires_at = patch.expires_at.unwrap_or(existing.expires_at);
                let next_due_at = patch.next_due_at.unwrap_or(existing.next_due_at);
                let status = patch.status.unwrap_or(existing.status).as_str();
                let retry_at = patch.retry_at.unwrap_or(existing.retry_at);
                let failures = match failures_i64 {
                    Some(v) => v,
                    None => to_i64(existing.failures, "automation failures")?,
                };
                transaction.execute(
                    "UPDATE automation SET
                        name = ?2,
                        trigger_json = ?3,
                        tz = ?4,
                        action_json = ?5,
                        expires_at = ?6,
                        next_due_at = ?7,
                        status = ?8,
                        retry_at = ?9,
                        failures = ?10,
                        time_updated = ?11
                     WHERE id = ?1",
                    params![
                        &id,
                        &name,
                        &trigger_json,
                        &tz,
                        &action_json,
                        expires_at,
                        next_due_at,
                        status,
                        retry_at,
                        failures,
                        now_ms,
                    ],
                )?;
                row_for(transaction, &id)
            })
        })
        .await
    }

    /// Commits a run settlement only when `run_count` matches `expected_run_count`
    /// and status permits the update.
    ///
    /// When `even_if_paused` is `false`, only `active` rows settle; when `true`,
    /// `active` and `paused` rows settle (never `done`). Returns `false` if the
    /// row is missing, stale, or in a disallowed status.
    pub async fn settle_automation(
        &self,
        id: &AutomationId,
        expected_run_count: u64,
        even_if_paused: bool,
        settle: AutomationSettle,
    ) -> Result<bool, StoreError> {
        let expected_run_count = to_i64(expected_run_count, "expected_run_count")?;
        let run_count = to_i64(settle.run_count, "automation run_count")?;
        let failures = to_i64(settle.failures, "automation failures")?;
        let last_output = settle
            .last_output
            .as_deref()
            .map(|out| bound_automation_output(out, AUTOMATION_MAX_OUTPUT_BYTES));
        let state_json = db::encode_json_opt(settle.state.as_ref())?;
        let status = settle.status.as_str();
        let last_outcome = settle
            .last_outcome
            .map(escape_types::AutomationOutcome::as_str);
        let last_message_id = settle
            .last_message_id
            .as_ref()
            .map(|mid| mid.as_str().to_owned());
        let id = id.as_str().to_owned();

        let sql = if even_if_paused {
            "UPDATE automation SET
                status = ?1,
                next_due_at = ?2,
                run_count = ?3,
                failures = ?4,
                last_run_at = ?5,
                last_message_id = ?6,
                last_outcome = ?7,
                last_output = ?8,
                retry_at = ?9,
                state_json = ?10,
                time_updated = ?11
             WHERE id = ?12 AND run_count = ?13 AND status != 'done'"
        } else {
            "UPDATE automation SET
                status = ?1,
                next_due_at = ?2,
                run_count = ?3,
                failures = ?4,
                last_run_at = ?5,
                last_message_id = ?6,
                last_outcome = ?7,
                last_output = ?8,
                retry_at = ?9,
                state_json = ?10,
                time_updated = ?11
             WHERE id = ?12 AND run_count = ?13 AND status = 'active'"
        };

        self.write(move |connection| {
            let changed = connection.execute(
                sql,
                params![
                    status,
                    settle.next_due_at,
                    run_count,
                    failures,
                    settle.last_run_at,
                    last_message_id.as_deref(),
                    last_outcome,
                    last_output.as_deref(),
                    settle.retry_at,
                    state_json.as_deref(),
                    settle.time_updated,
                    &id,
                    expected_run_count,
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Deletes an automation (cascading its `automation_run` history).
    pub async fn delete_automation(&self, id: &AutomationId) -> Result<bool, StoreError> {
        let id = id.as_str().to_owned();
        self.write(move |connection| {
            Ok(connection.execute("DELETE FROM automation WHERE id = ?1", [&id])? > 0)
        })
        .await
    }

    /// Inserts one run history record and prunes oldest rows beyond 100 for that automation.
    pub async fn record_automation_run(&self, run: AutomationRunRecord) -> Result<(), StoreError> {
        ensure_non_empty(&run.id, "automation run id")?;
        let output = run
            .output
            .as_deref()
            .map(|text| bound_automation_output(text, AUTOMATION_MAX_OUTPUT_BYTES));
        let automation_id = run.automation_id.as_str().to_owned();
        let cause = run.cause.as_str();
        let outcome = run.outcome.as_str();
        let session_id = run.session_id.as_ref().map(|sid| sid.as_str().to_owned());
        let message_id = run.message_id.as_ref().map(|mid| mid.as_str().to_owned());
        let max_keep = i64::try_from(MAX_RUN_LIMIT).unwrap_or(100);

        self.write(move |connection| {
            in_tx(connection, |transaction| {
                transaction.execute(
                    "INSERT INTO automation_run (
                        id, automation_id, cause, started_at, finished_at, duration_ms,
                        outcome, output, session_id, message_id, job_id
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        &run.id,
                        &automation_id,
                        cause,
                        run.started_at,
                        run.finished_at,
                        run.duration_ms,
                        outcome,
                        output.as_deref(),
                        session_id.as_deref(),
                        message_id.as_deref(),
                        run.job_id.as_deref(),
                    ],
                )?;
                transaction.execute(
                    "DELETE FROM automation_run
                     WHERE automation_id = ?1
                       AND id NOT IN (
                         SELECT id FROM automation_run
                         WHERE automation_id = ?1
                         ORDER BY started_at DESC, id DESC
                         LIMIT ?2
                       )",
                    params![&automation_id, max_keep],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Lists run history newest first for one automation.
    ///
    /// `limit == 0` uses 50; values above 100 are clamped.
    pub async fn list_automation_runs(
        &self,
        automation_id: &AutomationId,
        limit: usize,
    ) -> Result<Vec<AutomationRunRecord>, StoreError> {
        let cap = if limit == 0 {
            DEFAULT_RUN_LIMIT
        } else {
            limit.min(MAX_RUN_LIMIT)
        };
        let cap_i64 = i64::try_from(cap).unwrap_or(100);
        let automation_id = automation_id.as_str().to_owned();
        self.read(move |connection| {
            let mut statement = connection.prepare_cached(&LIST_RUNS_SQL)?;
            let mut rows = statement.query(params![&automation_id, cap_i64])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(decode_automation_run_row(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn row_for(connection: &Connection, id: &str) -> Result<Option<AutomationRow>, StoreError> {
    let mut statement = connection.prepare_cached(&GET_AUTOMATION_SQL)?;
    let row = statement
        .query_row([id], |row| Ok(decode_automation_row(row)))
        .optional()?;
    row.transpose()
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}

fn to_i64(value: u64, label: &str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::Invalid(format!("{label} exceeds i64::MAX")))
}
