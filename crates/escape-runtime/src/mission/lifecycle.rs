//! Mission epoch lifecycle, state-machine transitions and goal sync
//! (`docs/34-mission-runtime.md` §5.1.1, §9.2).

use escape_store::{MissionRow, NewMission, NewMissionEvent, StoreError};
use escape_types::payload::{EventPayload, MissionCreated, MissionStatusChanged};
use escape_types::{EventId, MissionId, MissionStatus, now_millis};
use serde_json::Value;

use crate::runtime::{CheckpointInfo, Runtime, RuntimeError};

use super::{default_budget, default_capability_profile};

const MAX_OBJECTIVE_CHARS: usize = 400;

impl Runtime {
    /// Active mission for the root session of `session_id`, if any.
    pub async fn active_mission(
        &self,
        session_id: &str,
    ) -> Result<Option<MissionRow>, RuntimeError> {
        let root = self.session_root_id(session_id).await;
        Ok(self.inner.config.store.active_mission(&root).await?)
    }

    /// Mission for a session: the active mission of its root session, else the
    /// newest mission epoch (any status).
    pub async fn mission_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<MissionRow>, RuntimeError> {
        let root = self.session_root_id(session_id).await;
        let store = &self.inner.config.store;
        if let Some(active) = store.active_mission(&root).await? {
            return Ok(Some(active));
        }
        Ok(store.latest_mission(&root).await?)
    }

    /// Resolves the active mission id for `session_id`'s root session.
    pub(crate) async fn active_mission_id(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, RuntimeError> {
        let root = self.session_root_id(session_id).await;
        Ok(self
            .inner
            .config
            .store
            .active_mission(&root)
            .await?
            .map(|mission| mission.id))
    }

    /// Ensures the root session of `session_id` has an active mission epoch.
    ///
    /// * An existing active mission is reused.
    /// * A paused mission is resumed (`paused -> active`).
    /// * A terminal or blocked latest mission opens a new active epoch whose
    ///   `parent_mission_id` links the prior immutable mission.
    ///
    /// The objective uses the explicit prompt text when supplied, then the
    /// root session title, then `"Untitled mission"`.
    pub async fn ensure_active_mission(
        &self,
        session_id: &str,
        objective: Option<&str>,
    ) -> Result<MissionRow, RuntimeError> {
        let root = self.session_root_id(session_id).await;
        let store = &self.inner.config.store;
        if let Some(active) = store.active_mission(&root).await? {
            return Ok(active);
        }
        let latest = store.latest_mission(&root).await?;
        let parent = match latest {
            Some(row) if row.status == MissionStatus::Paused.as_str() => {
                return self
                    .set_mission_status(
                        &row.id,
                        MissionStatus::Active,
                        Some("resumed on follow-up"),
                    )
                    .await;
            }
            Some(row) => Some(row.id),
            None => None,
        };
        let objective = self.resolve_objective(&root, objective).await;
        let now = now_millis();
        let mission_id = MissionId::new().into_inner();
        let profile = default_capability_profile();
        let budget = default_budget();
        let payload = MissionCreated {
            mission_id: mission_id.clone(),
            root_session_id: root.clone(),
            parent_mission_id: parent.clone(),
            status: MissionStatus::Active,
            objective: objective.clone(),
            constraints: Vec::new(),
            capability_profile: profile.clone(),
            budget: budget.clone(),
        };
        let event = NewMissionEvent {
            id: EventId::new().into_inner(),
            kind: "mission.created".to_owned(),
            created: now,
            session_id: Some(root.clone()),
            actor_session_id: None,
            repo_root: None,
            snapshot_hash: None,
            data: payload.data(),
        };
        let new_mission = NewMission {
            id: mission_id,
            root_session_id: root.clone(),
            parent_mission_id: parent,
            status: MissionStatus::Active.as_str().to_owned(),
            objective,
            constraints: Vec::new(),
            capability_profile: serde_json::to_value(&profile).map_err(|error| {
                RuntimeError::Task(format!("capability profile serialization failed: {error}"))
            })?,
            budget,
            created: now,
        };
        match store.create_mission(new_mission, event).await {
            Ok(row) => Ok(row),
            // A concurrent turn created the active epoch first: reuse it.
            Err(StoreError::Conflict(_)) => {
                if let Some(active) = store.active_mission(&root).await? {
                    return Ok(active);
                }
                Err(StoreError::Conflict(format!(
                    "mission for root session {root} could not be created"
                ))
                .into())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Applies a mission status transition through the ledger and writes a
    /// `"status"` checkpoint for the mission's root session.
    ///
    /// Same-status calls are idempotent no-ops; invalid transitions return a
    /// store validation error. Terminal states are absorbing.
    pub async fn set_mission_status(
        &self,
        mission_id: &str,
        status: MissionStatus,
        reason: Option<&str>,
    ) -> Result<MissionRow, RuntimeError> {
        let store = &self.inner.config.store;
        let Some(row) = store.get_mission(mission_id).await? else {
            return Err(StoreError::NotFound(format!("mission {mission_id}")).into());
        };
        let current = row.status.parse::<MissionStatus>().map_err(|_| {
            StoreError::Corrupt(format!(
                "mission {mission_id} has invalid status {:?}",
                row.status
            ))
        })?;
        if current == status {
            return Ok(row);
        }
        if !current.can_transition_to(status) {
            return Err(StoreError::Invalid(format!(
                "invalid mission transition {} -> {}",
                current.as_str(),
                status.as_str()
            ))
            .into());
        }
        let payload = MissionStatusChanged {
            mission_id: mission_id.to_owned(),
            from: current,
            to: status,
            reason: reason.map(str::to_owned),
        };
        let event = NewMissionEvent {
            id: EventId::new().into_inner(),
            kind: "mission.status.changed".to_owned(),
            created: now_millis(),
            session_id: Some(row.root_session_id.clone()),
            actor_session_id: None,
            repo_root: None,
            snapshot_hash: None,
            data: payload.data(),
        };
        store.append_mission_event(mission_id, event).await?;
        let updated = store
            .get_mission(mission_id)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("mission {mission_id}")))?;
        if let Err(error) = self
            .write_checkpoint_for_mission(&row.root_session_id, mission_id, "status", None)
            .await
        {
            tracing::warn!(
                session = %row.root_session_id,
                mission = %mission_id,
                %error,
                "failed to write mission status checkpoint"
            );
        }
        Ok(updated)
    }

    /// Syncs an active mission's status from the root session's current goal
    /// when the goal was updated in the current mission epoch.
    ///
    /// Goal `done` maps to mission `completed`, `failed`/`cancelled` map
    /// directly, and `paused`/`blocked` mirror the goal state. Goals updated
    /// before the mission was created are ignored so a prior terminal goal
    /// cannot close a new epoch.
    pub async fn sync_mission_from_goal(
        &self,
        session_id: &str,
    ) -> Result<Option<MissionRow>, RuntimeError> {
        let root = self.session_root_id(session_id).await;
        let store = &self.inner.config.store;
        let Some(mission) = store.active_mission(&root).await? else {
            return Ok(None);
        };
        let Some(goal) = store.get_goal(&root).await? else {
            return Ok(Some(mission));
        };
        let goal_updated = goal
            .pointer("/time/updated")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if goal_updated < mission.created {
            return Ok(Some(mission));
        }
        let mapped = match goal
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active")
        {
            "active" => MissionStatus::Active,
            "paused" => MissionStatus::Paused,
            "blocked" => MissionStatus::Blocked,
            "done" | "completed" => MissionStatus::Completed,
            "failed" => MissionStatus::Failed,
            "cancelled" => MissionStatus::Cancelled,
            _ => return Ok(Some(mission)),
        };
        let current = mission
            .status
            .parse::<MissionStatus>()
            .unwrap_or(MissionStatus::Active);
        if mapped == current || !current.can_transition_to(mapped) {
            return Ok(Some(mission));
        }
        self.set_mission_status(&mission.id, mapped, Some("goal status sync"))
            .await
            .map(Some)
    }

    /// Writes a manual/implicit checkpoint for the session's current (active or
    /// latest) mission. Returns `Ok(None)` when no mission exists yet.
    pub async fn mission_checkpoint(
        &self,
        session_id: &str,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<Option<CheckpointInfo>, RuntimeError> {
        let Some(mission) = self.mission_for_session(session_id).await? else {
            return Ok(None);
        };
        let info = self
            .write_checkpoint_for_mission(session_id, &mission.id, trigger, step)
            .await?;
        Ok(Some(info))
    }

    /// Resolves a mission objective from an explicit prompt, the root session
    /// title, or the default label.
    pub(crate) async fn resolve_objective(
        &self,
        root_session_id: &str,
        explicit: Option<&str>,
    ) -> String {
        if let Some(text) = explicit.map(str::trim).filter(|text| !text.is_empty()) {
            return truncate_objective(text);
        }
        let title = self
            .inner
            .config
            .store
            .get_session(root_session_id)
            .await
            .ok()
            .flatten()
            .and_then(|session| {
                session
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(truncate_objective)
            });
        title.unwrap_or_else(|| "Untitled mission".to_owned())
    }
}

fn truncate_objective(text: &str) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(MAX_OBJECTIVE_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}
