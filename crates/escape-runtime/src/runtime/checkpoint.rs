//! Durable checkpoint writer (`docs/34-mission-runtime.md` §4.4.2 / §5.1.3).
//!
//! A checkpoint is one durable `checkpoint.created` event; the store projects
//! it into `mission_checkpoint` in the same SQLite transaction. Destructive
//! observer repairs call [`Runtime::write_checkpoint`] and await the commit
//! before touching the target; if the write fails the action is aborted.
//!
//! When the session's root has an active mission, `missionID` carries the real
//! `mis_…` id and the row is projected under that mission. Without a mission
//! (P0 paths and early startup) `missionID` stays `None` and the store keys the
//! row by `sessionID` as the documented fallback.

use std::sync::atomic::Ordering;

use escape_types::CheckpointId;
use escape_types::payload::CheckpointCreated;
use serde_json::Value;

use super::{Runtime, RuntimeError};

/// Result of a committed checkpoint write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointInfo {
    /// Generated `chk_…` id.
    pub id: CheckpointId,
    /// Row creation timestamp (epoch ms) from the committed event.
    pub created: i64,
}

impl Runtime {
    /// Write a durable checkpoint for `session` and await its commit.
    ///
    /// Optional state fields are omitted, never `null`. Resolution of the
    /// active mission, the typed state and row read-back live here so the
    /// observer repair ladder and turn settlement share one writer.
    pub async fn write_checkpoint(
        &self,
        session: &str,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<CheckpointInfo, RuntimeError> {
        let mission_id = self.active_mission_id(session).await?;
        self.write_checkpoint_inner(session, mission_id.as_deref(), trigger, step)
            .await
    }

    /// Writes a checkpoint bound to an explicit mission id (used by mission
    /// status transitions even after the mission became terminal).
    pub(crate) async fn write_checkpoint_for_mission(
        &self,
        session: &str,
        mission_id: &str,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<CheckpointInfo, RuntimeError> {
        self.write_checkpoint_inner(session, Some(mission_id), trigger, step)
            .await
    }

    async fn write_checkpoint_inner(
        &self,
        session: &str,
        mission_id: Option<&str>,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<CheckpointInfo, RuntimeError> {
        if self.inner.checkpoint_fail.load(Ordering::SeqCst) {
            return Err(RuntimeError::Task(
                "checkpoint write failed: injected fault".to_owned(),
            ));
        }
        let id = CheckpointId::new();
        let state = self
            .mission_checkpoint_state(session, mission_id, trigger, step)
            .await?;
        let directory = self
            .inner
            .config
            .store
            .get_session(session)
            .await?
            .and_then(|value| {
                value
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        self.emit(
            session,
            &directory,
            CheckpointCreated {
                session_id: session.to_owned(),
                checkpoint_id: id.clone(),
                mission_id: mission_id.map(str::to_owned),
                trigger: trigger.to_owned(),
                step,
                state,
            },
        )
        .await?;
        // `emit` already awaited the durable SQLite transaction; read the
        // projected row back so the caller gets its committed timestamp and the
        // checkpoint is proven present before a destructive action proceeds.
        let rows = self
            .inner
            .config
            .store
            .checkpoints_for_session(session, 16)
            .await?;
        let stored = rows
            .into_iter()
            .find(|row| row.id == id.as_str())
            .ok_or_else(|| {
                RuntimeError::Task(format!(
                    "checkpoint {} was not projected into mission_checkpoint",
                    id.as_str()
                ))
            })?;
        Ok(CheckpointInfo {
            id,
            created: stored.created,
        })
    }

    /// Fault-injection seam for checkpoint failures (tests/self-diagnostics).
    ///
    /// Production never toggles this; it lets the repair-ladder tests prove a
    /// failed checkpoint aborts the destructive action and falls back to
    /// `Notify`.
    #[doc(hidden)]
    pub fn inject_checkpoint_failure(&self, enabled: bool) {
        self.inner.checkpoint_fail.store(enabled, Ordering::SeqCst);
    }
}
