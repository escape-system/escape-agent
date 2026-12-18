//! Mission CRUD and lists (`docs/34-mission-runtime.md` §5.1, §7.3).

use escape_types::MissionStatus;
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::db::{self, Store, in_tx};
use crate::error::StoreError;

use super::append_event_tx;
use super::clamp_limit;
use super::types::{MissionEventRow, MissionRow, MissionUpdate, NewMission, NewMissionEvent};

const MISSION_COLUMNS: &str = "id, root_session_id, parent_mission_id, status, objective, \
constraints_json, capability_profile_json, budget_json, inbox_watermark, outbox_watermark, \
created, updated, version";
const MISSION_EVENT_COLUMNS: &str = "id, mission_id, seq, created, kind, session_id, \
actor_session_id, repo_root, snapshot_hash, data_json";

impl Store {
    /// Creates a mission epoch and its initial `mission_event` (seq 1) in one
    /// transaction. Duplicate mission/event ids and a second active mission for
    /// the same root session are `Conflict`.
    pub async fn create_mission(
        &self,
        mission: NewMission,
        event: NewMissionEvent,
    ) -> Result<MissionRow, StoreError> {
        let NewMission {
            id,
            root_session_id,
            parent_mission_id,
            status,
            objective,
            constraints,
            capability_profile,
            budget,
            created,
        } = mission;
        let NewMissionEvent {
            id: event_id,
            kind: event_kind,
            created: event_created,
            session_id: event_session_id,
            actor_session_id: event_actor_session_id,
            repo_root: event_repo_root,
            snapshot_hash: event_snapshot_hash,
            data: event_data,
        } = event;
        ensure_non_empty(&id, "mission id")?;
        ensure_non_empty(&root_session_id, "mission root session id")?;
        ensure_non_empty(&event_id, "mission event id")?;
        ensure_non_empty(&event_kind, "mission event kind")?;
        let parsed_status = parse_status(&status)?;
        let constraints_json = serde_json::to_string(&constraints)?;
        let capability_profile_json = db::encode_json(&capability_profile)?;
        let budget_json = db::encode_json(&budget)?;
        let event_data_json = db::encode_json(&event_data)?;
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                ensure_mission_free(transaction, &id, &root_session_id, parsed_status)?;
                let duplicate_event: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM mission_event WHERE id = ?1",
                        [&event_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if duplicate_event.is_some() {
                    return Err(StoreError::Conflict(format!(
                        "mission event {event_id} already exists"
                    )));
                }
                transaction.execute(
                    "INSERT INTO mission
                        (id, root_session_id, parent_mission_id, status, objective,
                         constraints_json, capability_profile_json, budget_json, inbox_watermark,
                         outbox_watermark, created, updated, version)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, ?9, ?9, 1)",
                    params![
                        &id,
                        &root_session_id,
                        &parent_mission_id,
                        parsed_status.as_str(),
                        &objective,
                        &constraints_json,
                        &capability_profile_json,
                        &budget_json,
                        created
                    ],
                )?;
                transaction.execute(
                    "INSERT INTO mission_event
                        (id, mission_id, seq, created, kind, session_id, actor_session_id,
                         repo_root, snapshot_hash, data_json)
                     VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        &event_id,
                        &id,
                        event_created,
                        &event_kind,
                        &event_session_id,
                        &event_actor_session_id,
                        &event_repo_root,
                        &event_snapshot_hash,
                        &event_data_json
                    ],
                )?;
                get_mission_tx(transaction, &id)?.ok_or_else(|| {
                    StoreError::Corrupt(format!("mission {id} missing after insert"))
                })
            })
        })
        .await
    }

    /// Loads a mission by id.
    pub async fn get_mission(&self, id: &str) -> Result<Option<MissionRow>, StoreError> {
        let id = id.to_owned();
        self.read(move |connection| {
            let sql = format!("SELECT {MISSION_COLUMNS} FROM mission WHERE id = ?1");
            let row = connection
                .query_row(&sql, [&id], |row| Ok(mission_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Returns the unique active mission for a root session, if any.
    pub async fn active_mission(
        &self,
        root_session_id: &str,
    ) -> Result<Option<MissionRow>, StoreError> {
        let root_session_id = root_session_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {MISSION_COLUMNS} FROM mission
                 WHERE root_session_id = ?1 AND status = 'active'
                 ORDER BY created DESC, rowid DESC LIMIT 1"
            );
            let row = connection
                .query_row(&sql, [&root_session_id], |row| Ok(mission_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Returns the newest mission epoch for a root session (any status).
    pub async fn latest_mission(
        &self,
        root_session_id: &str,
    ) -> Result<Option<MissionRow>, StoreError> {
        let root_session_id = root_session_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {MISSION_COLUMNS} FROM mission
                 WHERE root_session_id = ?1
                 ORDER BY created DESC, rowid DESC LIMIT 1"
            );
            let row = connection
                .query_row(&sql, [&root_session_id], |row| Ok(mission_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Updates a mission row, validating `MissionStatus` transitions and
    /// bumping `version`/`updated`. Unknown missions are `NotFound`.
    pub async fn update_mission(
        &self,
        mission_id: &str,
        update: MissionUpdate,
    ) -> Result<MissionRow, StoreError> {
        ensure_non_empty(mission_id, "mission id")?;
        let mission_id = mission_id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                apply_mission_update(transaction, &mission_id, update)
            })
        })
        .await
    }

    /// Appends one `mission_event` with a dense per-mission seq and projects
    /// mission-state kinds in the same transaction. Duplicate event ids are
    /// `Conflict`.
    pub async fn append_mission_event(
        &self,
        mission_id: &str,
        event: NewMissionEvent,
    ) -> Result<i64, StoreError> {
        ensure_non_empty(mission_id, "mission id")?;
        ensure_non_empty(&event.id, "mission event id")?;
        ensure_non_empty(&event.kind, "mission event kind")?;
        let mission_id = mission_id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                append_event_tx(transaction, &mission_id, &event)
            })
        })
        .await
    }

    /// Lists mission events with `seq > after_seq` in ascending seq order.
    /// `limit == 0` uses 50; values above 500 are clamped.
    pub async fn mission_events(
        &self,
        mission_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<MissionEventRow>, StoreError> {
        let limit = clamp_limit(limit);
        let mission_id = mission_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {MISSION_EVENT_COLUMNS} FROM mission_event
                 WHERE mission_id = ?1 AND seq > ?2
                 ORDER BY seq ASC LIMIT ?3"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params![
                &mission_id,
                after_seq,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(mission_event_row(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn apply_mission_update(
    transaction: &Transaction<'_>,
    mission_id: &str,
    update: MissionUpdate,
) -> Result<MissionRow, StoreError> {
    let Some(row) = get_mission_tx(transaction, mission_id)? else {
        return Err(StoreError::NotFound(format!("mission {mission_id}")));
    };
    let current_status = row.status.parse::<MissionStatus>().map_err(|_| {
        StoreError::Corrupt(format!(
            "mission {mission_id} has invalid status {:?}",
            row.status
        ))
    })?;
    let next_status = match update.status.as_deref() {
        Some(value) => {
            let parsed = parse_status(value)?;
            if parsed != current_status && !current_status.can_transition_to(parsed) {
                return Err(StoreError::Invalid(format!(
                    "invalid mission transition {} -> {}",
                    current_status.as_str(),
                    parsed.as_str()
                )));
            }
            Some(parsed)
        }
        None => None,
    };
    if next_status == Some(MissionStatus::Active) && current_status != MissionStatus::Active {
        ensure_no_other_active(transaction, &row.root_session_id, mission_id)?;
    }
    let next_status = next_status.map_or_else(
        || current_status.as_str().to_owned(),
        |status| status.as_str().to_owned(),
    );
    let constraints = update.constraints.unwrap_or(row.constraints);
    let constraints_json = serde_json::to_string(&constraints)?;
    let capability_profile = update.capability_profile.unwrap_or(row.capability_profile);
    let capability_profile_json = db::encode_json(&capability_profile)?;
    let budget = update.budget.unwrap_or(row.budget);
    let budget_json = db::encode_json(&budget)?;
    transaction.execute(
        "UPDATE mission SET
            status = ?2, objective = ?3, constraints_json = ?4, capability_profile_json = ?5,
            budget_json = ?6, inbox_watermark = ?7, outbox_watermark = ?8,
            updated = ?9, version = version + 1
         WHERE id = ?1",
        params![
            mission_id,
            &next_status,
            update.objective.as_deref().unwrap_or(&row.objective),
            &constraints_json,
            &capability_profile_json,
            &budget_json,
            update
                .inbox_watermark
                .as_deref()
                .or(row.inbox_watermark.as_deref()),
            update
                .outbox_watermark
                .as_deref()
                .or(row.outbox_watermark.as_deref()),
            update.updated
        ],
    )?;
    get_mission_tx(transaction, mission_id)?
        .ok_or_else(|| StoreError::Corrupt(format!("mission {mission_id} missing after update")))
}

fn ensure_mission_free(
    transaction: &Transaction<'_>,
    id: &str,
    root_session_id: &str,
    status: MissionStatus,
) -> Result<(), StoreError> {
    let duplicate: Option<i64> = transaction
        .query_row("SELECT 1 FROM mission WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if duplicate.is_some() {
        return Err(StoreError::Conflict(format!("mission {id} already exists")));
    }
    if status == MissionStatus::Active {
        ensure_no_other_active(transaction, root_session_id, id)?;
    }
    Ok(())
}

fn ensure_no_other_active(
    transaction: &Transaction<'_>,
    root_session_id: &str,
    mission_id: &str,
) -> Result<(), StoreError> {
    let active: Option<String> = transaction
        .query_row(
            "SELECT id FROM mission
             WHERE root_session_id = ?1 AND status = 'active' AND id != ?2
             ORDER BY created DESC LIMIT 1",
            params![root_session_id, mission_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(active) = active {
        return Err(StoreError::Conflict(format!(
            "root session {root_session_id} already has active mission {active}"
        )));
    }
    Ok(())
}

fn get_mission_tx(
    transaction: &Transaction<'_>,
    id: &str,
) -> Result<Option<MissionRow>, StoreError> {
    let sql = format!("SELECT {MISSION_COLUMNS} FROM mission WHERE id = ?1");
    let row = transaction
        .query_row(&sql, [id], |row| Ok(mission_row(row)))
        .optional()?;
    row.transpose()
}

pub(crate) fn parse_status(value: &str) -> Result<MissionStatus, StoreError> {
    value.parse::<MissionStatus>().map_err(StoreError::Invalid)
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}

fn mission_row(row: &Row<'_>) -> Result<MissionRow, StoreError> {
    let constraints_json: String = row.get(5)?;
    let constraints: Vec<String> = serde_json::from_str(&constraints_json).map_err(|error| {
        StoreError::Corrupt(format!("mission constraints json is invalid: {error}"))
    })?;
    let capability_profile_json: String = row.get(6)?;
    let budget_json: String = row.get(7)?;
    let version: i64 = row.get(12)?;
    Ok(MissionRow {
        id: row.get(0)?,
        root_session_id: row.get(1)?,
        parent_mission_id: row.get(2)?,
        status: row.get(3)?,
        objective: row.get(4)?,
        constraints,
        capability_profile: db::decode_json(&capability_profile_json)?,
        budget: db::decode_json(&budget_json)?,
        inbox_watermark: row.get(8)?,
        outbox_watermark: row.get(9)?,
        created: row.get(10)?,
        updated: row.get(11)?,
        version: u32::try_from(version).map_err(|_| {
            StoreError::Corrupt(format!("mission version {version} is out of range"))
        })?,
    })
}

fn mission_event_row(row: &Row<'_>) -> Result<MissionEventRow, StoreError> {
    let data_json: String = row.get(9)?;
    Ok(MissionEventRow {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        seq: row.get(2)?,
        created: row.get(3)?,
        kind: row.get(4)?,
        session_id: row.get(5)?,
        actor_session_id: row.get(6)?,
        repo_root: row.get(7)?,
        snapshot_hash: row.get(8)?,
        data: db::decode_json(&data_json)?,
    })
}
