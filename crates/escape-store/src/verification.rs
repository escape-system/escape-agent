//! Verification ledger, mutation records and mission checkpoints
//! (`docs/34-mission-runtime.md` §4.3, §7.2, §7.3).
//!
//! The durable event log is the source of truth; the projection rows written
//! here in the same transaction back `verify_on_stop`, observer checkpoints and
//! audit queries. P0 stores the root/session id string in `mission_id` until
//! P1 adds the `mission` table.

use rusqlite::{OptionalExtension, Row, params, params_from_iter, types::Value as SqlValue};
use serde_json::Value;

use crate::db::{self, Store, in_tx};
use crate::error::StoreError;

const VERIFICATION_COLUMNS: &str = "id, created, session_id, actor_agent, repo_root, snapshot_hash, \
scope, paths_json, command, recipe_id, job_id, tool_call_id, source, status, exit_code, \
duration_ms, failure_signature, event_id, mission_id";
const MUTATION_COLUMNS: &str = "event_id, mission_id, session_id, actor_session_id, tool_call_id, \
tool, action, repo_root, snapshot_hash, files_json, created";
const CHECKPOINT_COLUMNS: &str = "id, mission_id, session_id, trigger, step, state_json, created";

/// One stored verification record (`verification_record`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationRecordRow {
    /// Verification id (`ver_…`).
    pub id: String,
    /// Creation time in epoch milliseconds (event `created`).
    pub created: i64,
    /// Session that produced the evidence.
    pub session_id: String,
    /// Actor agent, when recorded (reserved for P1).
    pub actor_agent: Option<String>,
    /// Repository root the verification ran in.
    pub repo_root: String,
    /// Snapshot digest the verification was run against.
    pub snapshot_hash: String,
    /// `root`, `subtree` or `paths`.
    pub scope: String,
    /// Covered path prefixes/globs for scoped verification.
    pub paths: Option<Vec<String>>,
    /// Shell command or recipe command.
    pub command: String,
    /// Verification recipe id, when run from a recipe.
    pub recipe_id: Option<String>,
    /// Conveyor job id, when run as a job.
    pub job_id: Option<String>,
    /// Tool call id, when run from a foreground tool call.
    pub tool_call_id: Option<String>,
    /// `shell`, `job`, `lane`, `recipe` or `subagent`.
    pub source: String,
    /// `queued`, `running`, `passed`, `failed`, `timeout` or `cancelled`.
    pub status: String,
    /// Process exit code, when available.
    pub exit_code: Option<i32>,
    /// Duration in milliseconds, when available.
    pub duration_ms: Option<i64>,
    /// Failure signature for blocker deduplication.
    pub failure_signature: Option<String>,
    /// Event id (`evt_…`) that produced this row.
    pub event_id: Option<String>,
    /// Mission id (P1); P0 leaves this `None`.
    pub mission_id: Option<String>,
}

/// One stored mutation record (`mutation_record`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecordRow {
    /// Event id (`evt_…`) of the `mutation.recorded` event.
    pub event_id: String,
    /// Mission id (P1); P0 stores the root/session id string.
    pub mission_id: String,
    /// Session that recorded the mutation.
    pub session_id: String,
    /// Acting session; falls back to `session_id` when the payload omits it.
    pub actor_session_id: String,
    /// Tool call id; empty string when unavailable.
    pub tool_call_id: String,
    /// Tool name (`write`, `edit`, `patch`, `symbol_edit`).
    pub tool: String,
    /// Action string, for example `fs.write`.
    pub action: String,
    /// Repository root the mutated files belong to.
    pub repo_root: String,
    /// Snapshot digest after the mutation.
    pub snapshot_hash: String,
    /// Repo-relative mutated files.
    pub files: Vec<String>,
    /// Creation time in epoch milliseconds (event `created`).
    pub created: i64,
}

/// One stored checkpoint (`mission_checkpoint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCheckpoint {
    /// Checkpoint id (`chk_…`).
    pub id: String,
    /// Mission id (P1); P0 stores the root/session id string.
    pub mission_id: String,
    /// Session that wrote the checkpoint.
    pub session_id: String,
    /// Trigger (`turn.settle`, `step_limit`, `observer.repair`, `compaction`,
    /// `recovery`, `status`, `deploy`, `manual`).
    pub trigger: String,
    /// Step index, when known.
    pub step: Option<u32>,
    /// Typed checkpoint state JSON.
    pub state: Value,
    /// Creation time in epoch milliseconds (event `created`).
    pub created: i64,
}

impl Store {
    /// Lists verification records, newest first.
    ///
    /// Every filter is optional; `limit == 0` uses the default 50 and values
    /// above 500 are clamped.
    pub async fn list_verifications(
        &self,
        repo_root: Option<&str>,
        snapshot_hash: Option<&str>,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<VerificationRecordRow>, StoreError> {
        let limit = clamp_limit(limit);
        let repo_root = repo_root.map(str::to_owned);
        let snapshot_hash = snapshot_hash.map(str::to_owned);
        let session_id = session_id.map(str::to_owned);
        self.read(move |connection| {
            let mut sql =
                format!("SELECT {VERIFICATION_COLUMNS} FROM verification_record WHERE 1 = 1");
            let mut values: Vec<SqlValue> = Vec::new();
            if let Some(repo_root) = &repo_root {
                sql.push_str(" AND repo_root = ?");
                values.push(SqlValue::Text(repo_root.clone()));
            }
            if let Some(snapshot_hash) = &snapshot_hash {
                sql.push_str(" AND snapshot_hash = ?");
                values.push(SqlValue::Text(snapshot_hash.clone()));
            }
            if let Some(session_id) = &session_id {
                sql.push_str(" AND session_id = ?");
                values.push(SqlValue::Text(session_id.clone()));
            }
            sql.push_str(" ORDER BY created DESC, id DESC LIMIT ?");
            values.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(verification_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Returns the stored nudge count for a blocker key, or `0` when absent.
    pub async fn nudge_count(
        &self,
        session_id: &str,
        repo_root: &str,
        snapshot_hash: &str,
        blocker_key: &str,
    ) -> Result<u32, StoreError> {
        let session_id = session_id.to_owned();
        let repo_root = repo_root.to_owned();
        let snapshot_hash = snapshot_hash.to_owned();
        let blocker_key = blocker_key.to_owned();
        self.read(move |connection| {
            let count: Option<i64> = connection
                .query_row(
                    "SELECT count FROM verify_nudge
                     WHERE session_id = ?1 AND repo_root = ?2
                       AND snapshot_hash = ?3 AND blocker_key = ?4",
                    params![&session_id, &repo_root, &snapshot_hash, &blocker_key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(count.map_or(0, |value| u32::try_from(value).unwrap_or(0)))
        })
        .await
    }

    /// Upserts a nudge counter, storing `count` as the new total.
    ///
    /// `first_at` is set to `now_ms` on the first insert and preserved on
    /// later writes; `last_at` becomes `now_ms`. Returns the stored count.
    /// This mirrors the `verification.nudge` projection so callers can bump the
    /// counter and then emit the durable event with the same `count` without
    /// double-incrementing.
    pub async fn bump_nudge(
        &self,
        session_id: &str,
        repo_root: &str,
        snapshot_hash: &str,
        blocker_key: &str,
        count: u32,
        now_ms: i64,
    ) -> Result<u32, StoreError> {
        let session_id = session_id.to_owned();
        let repo_root = repo_root.to_owned();
        let snapshot_hash = snapshot_hash.to_owned();
        let blocker_key = blocker_key.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                transaction.execute(
                    "INSERT INTO verify_nudge
                        (session_id, repo_root, snapshot_hash, blocker_key, count, first_at, last_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                     ON CONFLICT(session_id, repo_root, snapshot_hash, blocker_key)
                     DO UPDATE SET count = excluded.count, last_at = excluded.last_at",
                    params![
                        &session_id,
                        &repo_root,
                        &snapshot_hash,
                        &blocker_key,
                        i64::from(count),
                        now_ms,
                    ],
                )?;
                let stored: i64 = transaction.query_row(
                    "SELECT count FROM verify_nudge
                     WHERE session_id = ?1 AND repo_root = ?2
                       AND snapshot_hash = ?3 AND blocker_key = ?4",
                    params![&session_id, &repo_root, &snapshot_hash, &blocker_key],
                    |row| row.get(0),
                )?;
                Ok(u32::try_from(stored).unwrap_or(0))
            })
        })
        .await
    }

    /// Lists mutation records for a repo root, newest first.
    ///
    /// `limit == 0` uses the default 50 and values above 500 are clamped.
    pub async fn list_mutations(
        &self,
        repo_root: &str,
        limit: usize,
    ) -> Result<Vec<MutationRecordRow>, StoreError> {
        let limit = clamp_limit(limit);
        let repo_root = repo_root.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {MUTATION_COLUMNS} FROM mutation_record
                 WHERE repo_root = ?1 ORDER BY created DESC, rowid DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params![
                &repo_root,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(mutation_row(row)?);
            }
            Ok(items)
        })
        .await
    }

    /// Inserts a checkpoint directly. A duplicate id is a
    /// [`StoreError::Conflict`]; the event projection uses replace semantics
    /// for idempotent rebuilds.
    pub async fn insert_checkpoint(&self, checkpoint: StoredCheckpoint) -> Result<(), StoreError> {
        if checkpoint.id.trim().is_empty() {
            return Err(StoreError::Invalid(
                "checkpoint id must not be empty".to_owned(),
            ));
        }
        if checkpoint.mission_id.trim().is_empty() {
            return Err(StoreError::Invalid(
                "checkpoint mission id must not be empty".to_owned(),
            ));
        }
        if checkpoint.session_id.trim().is_empty() {
            return Err(StoreError::Invalid(
                "checkpoint session id must not be empty".to_owned(),
            ));
        }
        if checkpoint.trigger.trim().is_empty() {
            return Err(StoreError::Invalid(
                "checkpoint trigger must not be empty".to_owned(),
            ));
        }
        let StoredCheckpoint {
            id,
            mission_id,
            session_id,
            trigger,
            step,
            state,
            created,
        } = checkpoint;
        let state_json = db::encode_json(&state)?;
        let step = step.map(i64::from);
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let duplicate: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM mission_checkpoint WHERE id = ?1",
                        [&id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if duplicate.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "checkpoint {id} already exists"
                    )));
                }
                transaction.execute(
                    "INSERT INTO mission_checkpoint
                        (id, mission_id, session_id, trigger, step, state_json, created)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        &id,
                        &mission_id,
                        &session_id,
                        &trigger,
                        step,
                        &state_json,
                        created,
                    ],
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Returns the newest checkpoint for a mission id.
    pub async fn latest_checkpoint(
        &self,
        mission_id: &str,
    ) -> Result<Option<StoredCheckpoint>, StoreError> {
        let mission_id = mission_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {CHECKPOINT_COLUMNS} FROM mission_checkpoint
                 WHERE mission_id = ?1 ORDER BY created DESC, rowid DESC LIMIT 1"
            );
            let row = connection
                .query_row(&sql, [&mission_id], |row| Ok(checkpoint_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Lists checkpoints for a session, newest first.
    ///
    /// `limit == 0` uses the default 50 and values above 500 are clamped.
    pub async fn checkpoints_for_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<StoredCheckpoint>, StoreError> {
        let limit = clamp_limit(limit);
        let session_id = session_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {CHECKPOINT_COLUMNS} FROM mission_checkpoint
                 WHERE session_id = ?1 ORDER BY created DESC, rowid DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params![
                &session_id,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(checkpoint_row(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn clamp_limit(limit: usize) -> usize {
    if limit == 0 { 50 } else { limit.min(500) }
}

fn verification_row(row: &Row<'_>) -> Result<VerificationRecordRow, StoreError> {
    let paths_json: Option<String> = row.get(7)?;
    Ok(VerificationRecordRow {
        id: row.get(0)?,
        created: row.get(1)?,
        session_id: row.get(2)?,
        actor_agent: row.get(3)?,
        repo_root: row.get(4)?,
        snapshot_hash: row.get(5)?,
        scope: row.get(6)?,
        paths: decode_optional_string_list(paths_json.as_deref())?,
        command: row.get(8)?,
        recipe_id: row.get(9)?,
        job_id: row.get(10)?,
        tool_call_id: row.get(11)?,
        source: row.get(12)?,
        status: row.get(13)?,
        exit_code: row.get(14)?,
        duration_ms: row.get(15)?,
        failure_signature: row.get(16)?,
        event_id: row.get(17)?,
        mission_id: row.get(18)?,
    })
}

fn mutation_row(row: &Row<'_>) -> Result<MutationRecordRow, StoreError> {
    let files_json: String = row.get(9)?;
    Ok(MutationRecordRow {
        event_id: row.get(0)?,
        mission_id: row.get(1)?,
        session_id: row.get(2)?,
        actor_session_id: row.get(3)?,
        tool_call_id: row.get(4)?,
        tool: row.get(5)?,
        action: row.get(6)?,
        repo_root: row.get(7)?,
        snapshot_hash: row.get(8)?,
        files: decode_string_list(&files_json)?,
        created: row.get(10)?,
    })
}

fn checkpoint_row(row: &Row<'_>) -> Result<StoredCheckpoint, StoreError> {
    let step: Option<i64> = row.get(4)?;
    let step = match step {
        None => None,
        Some(value) => Some(u32::try_from(value).map_err(|_| {
            StoreError::Corrupt(format!("checkpoint step {value} is out of range"))
        })?),
    };
    let state_json: String = row.get(5)?;
    Ok(StoredCheckpoint {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        session_id: row.get(2)?,
        trigger: row.get(3)?,
        step,
        state: db::decode_json(&state_json)?,
        created: row.get(6)?,
    })
}

fn decode_optional_string_list(raw: Option<&str>) -> Result<Option<Vec<String>>, StoreError> {
    match raw {
        None => Ok(None),
        Some(text) => decode_string_list(text).map(Some),
    }
}

fn decode_string_list(raw: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(raw).map_err(|error| {
        StoreError::Corrupt(format!("stored string list json is invalid: {error}"))
    })
}
