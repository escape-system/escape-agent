//! Mission plan DAG persistence (`docs/34-mission-runtime.md` §5.1, §7.3, §9.3).

use std::collections::{BTreeMap, HashMap};

use escape_types::{EventPayload, PlanNodeStatus, PlanNodeStatusChanged, PlanNodeUpserted};
use rusqlite::{OptionalExtension, Row, Transaction, params};

use crate::db::{Store, in_tx};
use crate::error::StoreError;

use super::append_event_tx;
use super::types::{NewMissionEvent, NewPlanNode, PlanNodeRow};

const PLAN_NODE_COLUMNS: &str = "id, mission_id, title, status, depends_on_json, \
owner_session_id, parent_id, created, updated";

impl Store {
    /// Upserts one plan node after validating that the mission dependency graph
    /// stays acyclic, and appends `plan.node.upserted` in the same transaction.
    pub async fn upsert_plan_node(
        &self,
        node: NewPlanNode,
        event_id: &str,
        created: i64,
    ) -> Result<PlanNodeRow, StoreError> {
        ensure_non_empty(&node.id, "plan node id")?;
        ensure_non_empty(&node.mission_id, "plan node mission id")?;
        ensure_non_empty(event_id, "plan node event id")?;
        let parsed_status = node
            .status
            .parse::<PlanNodeStatus>()
            .map_err(StoreError::Invalid)?;
        let depends_on_json = serde_json::to_string(&node.depends_on)?;
        let event_id = event_id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let existing = plan_node_by_id(transaction, &node.id)?;
                if let Some(row) = &existing
                    && row.mission_id != node.mission_id
                {
                    return Err(StoreError::Conflict(format!(
                        "plan node {} belongs to mission {}",
                        node.id, row.mission_id
                    )));
                }
                validate_acyclic(transaction, &node.mission_id, &node.id, &node.depends_on)?;
                let row_created = existing
                    .as_ref()
                    .map_or_else(|| node.created.unwrap_or(created), |row| row.created);
                let row_updated = existing
                    .as_ref()
                    .map_or(created, |row| row.updated.max(created));
                transaction.execute(
                    "INSERT INTO mission_plan_node
                        (id, mission_id, title, status, depends_on_json, owner_session_id,
                         parent_id, created, updated)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(id) DO UPDATE SET
                        title = excluded.title,
                        status = excluded.status,
                        depends_on_json = excluded.depends_on_json,
                        owner_session_id = excluded.owner_session_id,
                        parent_id = excluded.parent_id,
                        updated = excluded.updated",
                    params![
                        &node.id,
                        &node.mission_id,
                        &node.title,
                        parsed_status.as_str(),
                        &depends_on_json,
                        &node.owner_session_id,
                        &node.parent_id,
                        row_created,
                        row_updated
                    ],
                )?;
                let payload = PlanNodeUpserted {
                    mission_id: node.mission_id.clone(),
                    node_id: node.id.clone(),
                    title: node.title.clone(),
                    status: parsed_status,
                    depends_on: node.depends_on.clone(),
                    owner_session_id: node.owner_session_id.clone(),
                    parent_id: node.parent_id.clone(),
                };
                let event = NewMissionEvent {
                    id: event_id,
                    kind: "plan.node.upserted".to_owned(),
                    created,
                    session_id: None,
                    actor_session_id: None,
                    repo_root: None,
                    snapshot_hash: None,
                    data: payload.data(),
                };
                append_event_tx(transaction, &node.mission_id, &event)?;
                Ok(PlanNodeRow {
                    id: node.id.clone(),
                    mission_id: node.mission_id.clone(),
                    title: node.title.clone(),
                    status: parsed_status.as_str().to_owned(),
                    depends_on: node.depends_on.clone(),
                    owner_session_id: node.owner_session_id.clone(),
                    parent_id: node.parent_id.clone(),
                    created: row_created,
                    updated: row_updated,
                })
            })
        })
        .await
    }

    /// Sets a plan node's status and appends `plan.node.status.changed` in the
    /// same transaction. Unknown mission/node pairs are `NotFound`.
    pub async fn set_plan_node_status(
        &self,
        mission_id: &str,
        node_id: &str,
        status: PlanNodeStatus,
        event_id: &str,
        created: i64,
    ) -> Result<PlanNodeRow, StoreError> {
        ensure_non_empty(mission_id, "plan node mission id")?;
        ensure_non_empty(node_id, "plan node id")?;
        ensure_non_empty(event_id, "plan node event id")?;
        let mission_id = mission_id.to_owned();
        let node_id = node_id.to_owned();
        let event_id = event_id.to_owned();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let Some(mut row) = plan_node_by_key(transaction, &mission_id, &node_id)? else {
                    return Err(StoreError::NotFound(format!(
                        "plan node {node_id} in mission {mission_id}"
                    )));
                };
                let updated = row.updated.max(created);
                transaction.execute(
                    "UPDATE mission_plan_node SET status = ?3, updated = ?4
                     WHERE id = ?1 AND mission_id = ?2",
                    params![&node_id, &mission_id, status.as_str(), updated],
                )?;
                let payload = PlanNodeStatusChanged {
                    mission_id: mission_id.clone(),
                    node_id: node_id.clone(),
                    status,
                };
                let event = NewMissionEvent {
                    id: event_id,
                    kind: "plan.node.status.changed".to_owned(),
                    created,
                    session_id: None,
                    actor_session_id: None,
                    repo_root: None,
                    snapshot_hash: None,
                    data: payload.data(),
                };
                append_event_tx(transaction, &mission_id, &event)?;
                status.as_str().clone_into(&mut row.status);
                row.updated = updated;
                Ok(row)
            })
        })
        .await
    }

    /// Lists plan nodes for a mission in creation order (capped at 500).
    pub async fn list_plan_nodes(&self, mission_id: &str) -> Result<Vec<PlanNodeRow>, StoreError> {
        let mission_id = mission_id.to_owned();
        self.read(move |connection| {
            let sql = format!(
                "SELECT {PLAN_NODE_COLUMNS} FROM mission_plan_node
                 WHERE mission_id = ?1 ORDER BY created ASC, rowid ASC LIMIT 500"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query([&mission_id])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(plan_node_row(row)?);
            }
            Ok(items)
        })
        .await
    }
}

fn validate_acyclic(
    transaction: &Transaction<'_>,
    mission_id: &str,
    node_id: &str,
    depends_on: &[String],
) -> Result<(), StoreError> {
    if depends_on.iter().any(|dep| dep == node_id) {
        return Err(StoreError::Invalid(format!(
            "plan node {node_id} cannot depend on itself"
        )));
    }
    let mut graph = load_dependency_graph(transaction, mission_id)?;
    graph.insert(node_id.to_owned(), depends_on.to_vec());
    if dependency_cycle(&graph) {
        return Err(StoreError::Invalid(format!(
            "plan node {node_id} creates a dependency cycle"
        )));
    }
    Ok(())
}

fn load_dependency_graph(
    transaction: &Transaction<'_>,
    mission_id: &str,
) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
    let mut statement = transaction
        .prepare("SELECT id, depends_on_json FROM mission_plan_node WHERE mission_id = ?1")?;
    let rows = statement.query_map([mission_id], |row| {
        let id: String = row.get(0)?;
        let deps_json: String = row.get(1)?;
        Ok((id, deps_json))
    })?;
    let mut graph = BTreeMap::new();
    for row in rows {
        let (id, deps_json) = row?;
        let deps: Vec<String> = serde_json::from_str(&deps_json).map_err(|error| {
            StoreError::Corrupt(format!(
                "plan node {id} depends_on json is invalid: {error}"
            ))
        })?;
        graph.insert(id, deps);
    }
    Ok(graph)
}

fn dependency_cycle(graph: &BTreeMap<String, Vec<String>>) -> bool {
    fn visit(
        node: &str,
        graph: &BTreeMap<String, Vec<String>>,
        state: &mut HashMap<String, u8>,
    ) -> bool {
        match state.get(node).copied() {
            Some(1) => return true,
            Some(2) => return false,
            _ => {}
        }
        state.insert(node.to_owned(), 1);
        if let Some(deps) = graph.get(node) {
            for dep in deps {
                if visit(dep, graph, state) {
                    return true;
                }
            }
        }
        state.insert(node.to_owned(), 2);
        false
    }
    let mut state = HashMap::new();
    graph.keys().any(|node| visit(node, graph, &mut state))
}

fn plan_node_by_id(
    transaction: &Transaction<'_>,
    node_id: &str,
) -> Result<Option<PlanNodeRow>, StoreError> {
    let sql = format!("SELECT {PLAN_NODE_COLUMNS} FROM mission_plan_node WHERE id = ?1");
    let row = transaction
        .query_row(&sql, [node_id], |row| Ok(plan_node_row(row)))
        .optional()?;
    row.transpose()
}

fn plan_node_by_key(
    transaction: &Transaction<'_>,
    mission_id: &str,
    node_id: &str,
) -> Result<Option<PlanNodeRow>, StoreError> {
    let sql = format!(
        "SELECT {PLAN_NODE_COLUMNS} FROM mission_plan_node
         WHERE id = ?1 AND mission_id = ?2"
    );
    let row = transaction
        .query_row(&sql, params![node_id, mission_id], |row| {
            Ok(plan_node_row(row))
        })
        .optional()?;
    row.transpose()
}

fn plan_node_row(row: &Row<'_>) -> Result<PlanNodeRow, StoreError> {
    let depends_on_json: String = row.get(4)?;
    let depends_on: Vec<String> = serde_json::from_str(&depends_on_json).map_err(|error| {
        StoreError::Corrupt(format!("plan node depends_on json is invalid: {error}"))
    })?;
    Ok(PlanNodeRow {
        id: row.get(0)?,
        mission_id: row.get(1)?,
        title: row.get(2)?,
        status: row.get(3)?,
        depends_on,
        owner_session_id: row.get(5)?,
        parent_id: row.get(6)?,
        created: row.get(7)?,
        updated: row.get(8)?,
    })
}

fn ensure_non_empty(value: &str, label: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}
