//! Durable checkpoint writer (`docs/34` §4.4.2 / §5.1.3).
//!
//! A checkpoint is one durable `checkpoint.created` event; the store projects
//! it into `mission_checkpoint` in the same SQLite transaction. Destructive
//! observer repairs call [`Runtime::write_checkpoint`] and await the commit
//! before touching the target; if the write fails the action is aborted.

use std::sync::atomic::Ordering;

use oc_types::CheckpointId;
use oc_types::payload::CheckpointCreated;
use serde_json::{Map, Value, json};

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
    /// Minimal P0 state fields: `schemaVersion`, `trigger`, optional `step`,
    /// `activeChildren` and `openJobs` (omitted when empty). `activeWaits` and
    /// the richer mission fields land with the P1 ledger; optional fields are
    /// omitted, never `null`. `missionID` is left `None` so the P0 store
    /// projection keys the row by `sessionID` (documented fallback until P1
    /// missions exist).
    pub async fn write_checkpoint(
        &self,
        session: &str,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<CheckpointInfo, RuntimeError> {
        if self.inner.checkpoint_fail.load(Ordering::SeqCst) {
            return Err(RuntimeError::Task(
                "checkpoint write failed: injected fault".to_owned(),
            ));
        }
        let id = CheckpointId::new();
        let state = self.checkpoint_state(session, trigger, step).await?;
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
                mission_id: None,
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
            .checkpoints_for_session(session, 8)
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

    async fn checkpoint_state(
        &self,
        session: &str,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<Value, RuntimeError> {
        let mut state = Map::new();
        state.insert("schemaVersion".to_owned(), json!(1));
        state.insert("trigger".to_owned(), json!(trigger));
        if let Some(step) = step {
            state.insert("step".to_owned(), json!(step));
        }
        let children = self.inner.config.store.children(session).await?;
        let active_children: Vec<String> = children
            .into_iter()
            .filter(|child| {
                matches!(child.status.as_str(), "busy" | "waiting_permission")
                    || self.is_actor_running(&child.id)
            })
            .map(|child| child.id)
            .collect();
        if !active_children.is_empty() {
            state.insert("activeChildren".to_owned(), json!(active_children));
        }
        if let Some(jobs) = self.jobs() {
            let open_jobs: Vec<String> = jobs
                .jobs(None, false)
                .await
                .into_iter()
                .filter(|job| {
                    job.owner_session.as_deref() == Some(session)
                        || job.notify_session_id.as_deref() == Some(session)
                        || job
                            .subscribers
                            .iter()
                            .any(|subscriber| subscriber == session)
                })
                .map(|job| job.id)
                .collect();
            if !open_jobs.is_empty() {
                state.insert("openJobs".to_owned(), json!(open_jobs));
            }
        }
        Ok(Value::Object(state))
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
