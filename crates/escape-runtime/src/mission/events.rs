//! Mission ledger event helpers and capability/delegation mutations
//! (`docs/34-mission-runtime.md` §5.1.1, §5.2).

use escape_store::{MissionEventRow, MissionRow, MissionUpdate, NewMissionEvent, StoreError};
use escape_types::payload::{
    EventPayload, MissionBudgetUpdated, MissionCapabilityDelegated, MissionCapabilityUpdated,
    MissionConstraintsUpdated, MissionGoalUpdated,
};
use escape_types::{CapabilityGrant, CapabilityProfile, EventId, now_millis};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Builds one `mission_event` row with a fresh `evt_…` id and current time.
    #[must_use]
    pub(crate) fn new_mission_event(
        kind: &str,
        data: Value,
        session_id: Option<&str>,
    ) -> NewMissionEvent {
        NewMissionEvent {
            id: EventId::new().into_inner(),
            kind: kind.to_owned(),
            created: now_millis(),
            session_id: session_id.map(str::to_owned),
            actor_session_id: None,
            repo_root: None,
            snapshot_hash: None,
            data,
        }
    }

    /// Appends one typed mission ledger event and returns its dense per-mission
    /// sequence number. Validates that the mission exists first.
    pub async fn append_mission_event(
        &self,
        mission_id: &str,
        kind: &str,
        data: Value,
        session_id: Option<&str>,
    ) -> Result<i64, RuntimeError> {
        let store = &self.inner.config.store;
        if store.get_mission(mission_id).await?.is_none() {
            return Err(StoreError::NotFound(format!("mission {mission_id}")).into());
        }
        let event = Self::new_mission_event(kind, data, session_id);
        Ok(store.append_mission_event(mission_id, event).await?)
    }

    /// Lists ledger events for a mission ordered by dense sequence.
    pub async fn mission_events(
        &self,
        mission_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<MissionEventRow>, RuntimeError> {
        Ok(self
            .inner
            .config
            .store
            .mission_events(mission_id, after_seq, limit)
            .await?)
    }

    async fn mission_after_event(&self, mission_id: &str) -> Result<MissionRow, RuntimeError> {
        self.inner
            .config
            .store
            .get_mission(mission_id)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("mission {mission_id}")).into())
    }

    /// Updates the mission objective via `mission.goal.updated`.
    pub async fn update_mission_goal(
        &self,
        mission_id: &str,
        objective: &str,
    ) -> Result<MissionRow, RuntimeError> {
        let mission = self.get_mission_row(mission_id).await?;
        let data = MissionGoalUpdated {
            mission_id: mission_id.to_owned(),
            objective: objective.to_owned(),
        }
        .data();
        self.append_mission_event(
            mission_id,
            "mission.goal.updated",
            data,
            Some(mission.root_session_id.as_str()),
        )
        .await?;
        self.mission_after_event(mission_id).await
    }

    /// Replaces the mission constraints via `mission.constraints.updated`.
    pub async fn update_mission_constraints(
        &self,
        mission_id: &str,
        constraints: Vec<String>,
    ) -> Result<MissionRow, RuntimeError> {
        let mission = self.get_mission_row(mission_id).await?;
        let data = MissionConstraintsUpdated {
            mission_id: mission_id.to_owned(),
            constraints,
        }
        .data();
        self.append_mission_event(
            mission_id,
            "mission.constraints.updated",
            data,
            Some(mission.root_session_id.as_str()),
        )
        .await?;
        self.mission_after_event(mission_id).await
    }

    /// Replaces the mission capability profile via
    /// `mission.capability.updated`.
    pub async fn update_mission_capability(
        &self,
        mission_id: &str,
        capability_profile: CapabilityProfile,
    ) -> Result<MissionRow, RuntimeError> {
        let mission = self.get_mission_row(mission_id).await?;
        let data = MissionCapabilityUpdated {
            mission_id: mission_id.to_owned(),
            capability_profile,
        }
        .data();
        self.append_mission_event(
            mission_id,
            "mission.capability.updated",
            data,
            Some(mission.root_session_id.as_str()),
        )
        .await?;
        self.mission_after_event(mission_id).await
    }

    /// Records a scoped capability delegation for a child session via
    /// `mission.capability.delegated`. The event is ledger-only (the profile
    /// projection is updated separately with [`Self::update_mission_capability`]
    /// when the delegation narrows or extends the stored profile).
    pub async fn delegate_capabilities(
        &self,
        mission_id: &str,
        session_id: &str,
        source_session_id: Option<&str>,
        grants: Vec<CapabilityGrant>,
    ) -> Result<i64, RuntimeError> {
        self.get_mission_row(mission_id).await?;
        let data = MissionCapabilityDelegated {
            mission_id: mission_id.to_owned(),
            session_id: session_id.to_owned(),
            source_session_id: source_session_id.map(str::to_owned),
            grants,
        }
        .data();
        let event = Self::new_mission_event("mission.capability.delegated", data, Some(session_id));
        Ok(self
            .inner
            .config
            .store
            .append_mission_event(mission_id, event)
            .await?)
    }

    /// Replaces the mission budget JSON via `mission.budget.updated`.
    pub async fn update_mission_budget(
        &self,
        mission_id: &str,
        budget: Value,
    ) -> Result<MissionRow, RuntimeError> {
        let mission = self.get_mission_row(mission_id).await?;
        let data = MissionBudgetUpdated {
            mission_id: mission_id.to_owned(),
            budget,
        }
        .data();
        self.append_mission_event(
            mission_id,
            "mission.budget.updated",
            data,
            Some(mission.root_session_id.as_str()),
        )
        .await?;
        self.mission_after_event(mission_id).await
    }

    /// Records (or advances) a mission watermark without erasing existing
    /// values. Returns the updated row.
    pub async fn update_mission_watermarks(
        &self,
        mission_id: &str,
        inbox_watermark: Option<&str>,
        outbox_watermark: Option<&str>,
    ) -> Result<MissionRow, RuntimeError> {
        self.get_mission_row(mission_id).await?;
        let updated = self
            .inner
            .config
            .store
            .update_mission(
                mission_id,
                MissionUpdate {
                    inbox_watermark: inbox_watermark.map(str::to_owned),
                    outbox_watermark: outbox_watermark.map(str::to_owned),
                    updated: now_millis(),
                    ..MissionUpdate::default()
                },
            )
            .await?;
        Ok(updated)
    }

    async fn get_mission_row(&self, mission_id: &str) -> Result<MissionRow, RuntimeError> {
        self.inner
            .config
            .store
            .get_mission(mission_id)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("mission {mission_id}")).into())
    }
}
