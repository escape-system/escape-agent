//! Durable safe deploy runs (`docs/34-mission-runtime.md` §6.2, §7.4).
//!
//! One `deploy_run` row tracks each deploy job's service, paths, artifact
//! digest and phase. Rows are written synchronously before/after phase
//! transitions so boot recovery can finish or roll back open runs.

use escape_types::DeployPhase;
use rusqlite::{OptionalExtension, Row, params};

use crate::db::{DEFAULT_LIMIT, MAX_LIMIT, Store, in_tx};
use crate::error::StoreError;

const DEPLOY_RUN_COLUMNS: &str = "id, service_id, repo_id, artifact_path, target_path, \
artifact_digest, previous_target_path, rollback_path, phase, error, created, updated";

/// One stored safe deploy run (`deploy_run`).
///
/// `artifact_digest` is an empty string until the run reaches `staged` and the
/// digest is recorded through [`Store::update_deploy_phase`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployRunRow {
    /// Deploy job id (`job_…`); primary key.
    pub id: String,
    /// Target service id from the workspace manifest.
    pub service_id: String,
    /// Owning repository id from the workspace manifest.
    pub repo_id: String,
    /// Artifact path (resolved by the deploy runner).
    pub artifact_path: String,
    /// Live target path (never a `*.db` / `*.db-wal` / `*.db-shm` path).
    pub target_path: String,
    /// Artifact digest, empty until `staged`.
    pub artifact_digest: String,
    /// Previous target path moved aside during the swap, when any.
    pub previous_target_path: Option<String>,
    /// Backup path used for rollback, when any.
    pub rollback_path: Option<String>,
    /// Current lifecycle phase.
    pub phase: DeployPhase,
    /// Failure/rollback reason for the current phase, when any.
    pub error: Option<String>,
    /// Creation time in epoch milliseconds.
    pub created: i64,
    /// Last update time in epoch milliseconds.
    pub updated: i64,
}

/// Patch applied by [`Store::update_deploy_phase`].
///
/// `phase`, `error` and `updated` are written unconditionally (passing
/// `error: None` clears the stored error). The optional path/digest fields are
/// only overwritten when `Some`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployPhaseUpdate {
    /// New lifecycle phase.
    pub phase: DeployPhase,
    /// New error value (`None` clears the stored error).
    pub error: Option<String>,
    /// Previous target path to record, when known.
    pub previous_target_path: Option<String>,
    /// Rollback backup path to record, when known.
    pub rollback_path: Option<String>,
    /// Artifact digest to record, when known.
    pub artifact_digest: Option<String>,
    /// Update time in epoch milliseconds.
    pub updated: i64,
}

impl Store {
    /// Inserts or replaces one deploy run row atomically.
    pub async fn save_deploy_run(&self, run: DeployRunRow) -> Result<(), StoreError> {
        ensure_non_empty(&run.id, "deploy run id")?;
        ensure_non_empty(&run.service_id, "deploy run service id")?;
        ensure_non_empty(&run.repo_id, "deploy run repo id")?;
        ensure_non_empty(&run.artifact_path, "deploy run artifact path")?;
        ensure_non_empty(&run.target_path, "deploy run target path")?;
        let DeployRunRow {
            id,
            service_id,
            repo_id,
            artifact_path,
            target_path,
            artifact_digest,
            previous_target_path,
            rollback_path,
            phase,
            error,
            created,
            updated,
        } = run;
        let phase = phase.as_str();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                transaction.execute(
                    "INSERT INTO deploy_run
                        (id, service_id, repo_id, artifact_path, target_path, artifact_digest,
                         previous_target_path, rollback_path, phase, error, created, updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(id) DO UPDATE SET
                        service_id = excluded.service_id,
                        repo_id = excluded.repo_id,
                        artifact_path = excluded.artifact_path,
                        target_path = excluded.target_path,
                        artifact_digest = excluded.artifact_digest,
                        previous_target_path = excluded.previous_target_path,
                        rollback_path = excluded.rollback_path,
                        phase = excluded.phase,
                        error = excluded.error,
                        created = excluded.created,
                        updated = excluded.updated",
                    params![
                        &id,
                        &service_id,
                        &repo_id,
                        &artifact_path,
                        &target_path,
                        &artifact_digest,
                        &previous_target_path,
                        &rollback_path,
                        phase,
                        &error,
                        created,
                        updated
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Loads one deploy run by job id.
    pub async fn get_deploy_run(&self, id: &str) -> Result<Option<DeployRunRow>, StoreError> {
        let id = id.to_owned();
        self.read(move |connection| {
            let sql = format!("SELECT {DEPLOY_RUN_COLUMNS} FROM deploy_run WHERE id = ?1");
            let row = connection
                .query_row(&sql, [&id], |row| Ok(deploy_run_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Updates the phase/error (and optional digest/backup paths) of a run.
    ///
    /// Returns the updated row, or `None` when no run has `id`.
    pub async fn update_deploy_phase(
        &self,
        id: &str,
        update: DeployPhaseUpdate,
    ) -> Result<Option<DeployRunRow>, StoreError> {
        ensure_non_empty(id, "deploy run id")?;
        let id = id.to_owned();
        let DeployPhaseUpdate {
            phase,
            error,
            previous_target_path,
            rollback_path,
            artifact_digest,
            updated,
        } = update;
        let phase = phase.as_str();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let changed = transaction.execute(
                    "UPDATE deploy_run SET
                        phase = ?1,
                        error = ?2,
                        updated = ?3,
                        artifact_digest = COALESCE(?4, artifact_digest),
                        previous_target_path = COALESCE(?5, previous_target_path),
                        rollback_path = COALESCE(?6, rollback_path)
                     WHERE id = ?7",
                    params![
                        phase,
                        &error,
                        updated,
                        &artifact_digest,
                        &previous_target_path,
                        &rollback_path,
                        &id
                    ],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                let sql = format!("SELECT {DEPLOY_RUN_COLUMNS} FROM deploy_run WHERE id = ?1");
                let row = transaction
                    .query_row(&sql, [&id], |row| Ok(deploy_run_row(row)))
                    .optional()?;
                row.transpose()
            })
        })
        .await
    }

    /// Lists non-terminal deploy runs oldest first for boot recovery.
    ///
    /// Open phases are `pending`, `staging`, `staged`, `swapping`, `restarting`,
    /// `verifying` and `rolling_back`; ordering is `created ASC, id ASC`.
    pub async fn open_deploy_runs(&self) -> Result<Vec<DeployRunRow>, StoreError> {
        let sql = format!(
            "SELECT {DEPLOY_RUN_COLUMNS} FROM deploy_run
             WHERE phase IN (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ORDER BY created ASC, id ASC"
        );
        self.read(move |connection| {
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params![
                DeployPhase::Pending.as_str(),
                DeployPhase::Staging.as_str(),
                DeployPhase::Staged.as_str(),
                DeployPhase::Swapping.as_str(),
                DeployPhase::Restarting.as_str(),
                DeployPhase::Verifying.as_str(),
                DeployPhase::RollingBack.as_str(),
            ])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(deploy_run_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Lists deploy runs newest first, optionally filtered by service id.
    ///
    /// `limit == 0` uses 50; values above 500 are clamped.
    pub async fn list_deploy_runs(
        &self,
        service_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DeployRunRow>, StoreError> {
        let cap = if limit == 0 {
            DEFAULT_LIMIT
        } else {
            limit.min(MAX_LIMIT)
        };
        let cap_i64 = i64::try_from(cap).unwrap_or(i64::from(i32::MAX));
        let service_id = service_id.map(str::to_owned);
        self.read(move |connection| {
            let mut items = Vec::new();
            if let Some(service_id) = &service_id {
                let sql = format!(
                    "SELECT {DEPLOY_RUN_COLUMNS} FROM deploy_run
                     WHERE service_id = ?1 ORDER BY created DESC, id DESC LIMIT ?2"
                );
                let mut statement = connection.prepare(&sql)?;
                let mut rows = statement.query(params![service_id, cap_i64])?;
                while let Some(row) = rows.next()? {
                    items.push(deploy_run_row(row)?);
                }
            } else {
                let sql = format!(
                    "SELECT {DEPLOY_RUN_COLUMNS} FROM deploy_run
                     ORDER BY created DESC, id DESC LIMIT ?1"
                );
                let mut statement = connection.prepare(&sql)?;
                let mut rows = statement.query(params![cap_i64])?;
                while let Some(row) = rows.next()? {
                    items.push(deploy_run_row(row)?);
                }
            }
            Ok(items)
        })
        .await
    }
}

fn deploy_run_row(row: &Row<'_>) -> Result<DeployRunRow, StoreError> {
    let phase_text: String = row.get(8)?;
    let phase = phase_text.parse::<DeployPhase>().map_err(|_| {
        StoreError::Corrupt(format!("unknown deploy phase {phase_text:?} in deploy_run"))
    })?;
    Ok(DeployRunRow {
        id: row.get(0)?,
        service_id: row.get(1)?,
        repo_id: row.get(2)?,
        artifact_path: row.get(3)?,
        target_path: row.get(4)?,
        artifact_digest: row.get(5)?,
        previous_target_path: row.get(6)?,
        rollback_path: row.get(7)?,
        phase,
        error: row.get(9)?,
        created: row.get(10)?,
        updated: row.get(11)?,
    })
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}
