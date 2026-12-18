//! Wait-ledger mirroring (`docs/34-mission-runtime.md` §4.2.2, §5.1.1).
//!
//! The Wait Manager is in-memory, but every transition is mirrored into the
//! active mission's `mission_event` log as `wait.registered`, `wait.detached`,
//! `wait.settled` and `wait.background_requested` rows. Synchronous transition
//! paths spawn the append; tests poll the store for the row.

use escape_store::NewMissionEvent;
use escape_types::payload::{
    EventPayload, WaitBackgroundRequested, WaitDetached, WaitRegistered, WaitSettled,
};
use escape_types::{EventId, WaitInfo, now_millis};
use serde_json::Value;

use crate::runtime::Runtime;

impl Runtime {
    async fn append_active_mission_event(&self, session_id: &str, kind: &str, data: Value) {
        let root = self.session_root_id(session_id).await;
        let store = &self.inner.config.store;
        let Ok(Some(mission)) = store.active_mission(&root).await else {
            return;
        };
        let event = NewMissionEvent {
            id: EventId::new().into_inner(),
            kind: kind.to_owned(),
            created: now_millis(),
            session_id: Some(session_id.to_owned()),
            actor_session_id: None,
            repo_root: None,
            snapshot_hash: None,
            data,
        };
        if let Err(error) = store.append_mission_event(&mission.id, event).await {
            tracing::warn!(session = %session_id, %error, "failed to mirror wait event into mission ledger");
        }
    }

    pub(crate) async fn record_wait_ledger(&self, session_id: &str, kind: &str, wait: &WaitInfo) {
        let data = match kind {
            "wait.registered" => WaitRegistered {
                session_id: session_id.to_owned(),
                wait: wait.clone(),
            }
            .data(),
            "wait.detached" => WaitDetached {
                session_id: session_id.to_owned(),
                wait: wait.clone(),
            }
            .data(),
            _ => WaitSettled {
                session_id: session_id.to_owned(),
                wait: wait.clone(),
            }
            .data(),
        };
        self.append_active_mission_event(session_id, kind, data)
            .await;
    }

    pub(crate) fn spawn_wait_ledger(&self, session_id: String, kind: &'static str, wait: WaitInfo) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let runtime = self.clone();
        handle.spawn(async move {
            runtime.record_wait_ledger(&session_id, kind, &wait).await;
        });
    }

    pub(crate) async fn record_wait_background_requested(
        &self,
        session_id: &str,
        detached_wait_ids: Vec<String>,
        noop: bool,
    ) {
        let data = WaitBackgroundRequested {
            session_id: session_id.to_owned(),
            detached_wait_ids,
            noop,
        }
        .data();
        self.append_active_mission_event(session_id, "wait.background_requested", data)
            .await;
    }

    pub(crate) fn spawn_wait_background_requested(
        &self,
        session_id: String,
        detached_wait_ids: Vec<String>,
        noop: bool,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let runtime = self.clone();
        handle.spawn(async move {
            runtime
                .record_wait_background_requested(&session_id, detached_wait_ids, noop)
                .await;
        });
    }
}
