use escape_types::SessionStatus;
use escape_types::payload::SessionStatusUpdated;
use serde_json::Value;

use crate::runtime::Runtime;

impl Runtime {
    /// Marks the session busy for the whole compaction when no execution owns
    /// the status, so the UI cannot show `idle` while a manual/observer
    /// compaction runs. Returns whether this call owns the status.
    ///
    /// `time_compacting` has no store writer today; `time_busy`/`time_idle` are
    /// the durable pair the wire status is derived from, so a compaction that
    /// starts from an idle session marks itself busy and clears it after.
    pub(super) async fn begin_compaction_activity(&self, session: &str, directory: &str) -> bool {
        let store = &self.inner.config.store;
        let value = match store.get_session(session).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(session = %session, error = %error, "could not read the session before compaction");
                return false;
            }
        };
        let busy = value
            .as_ref()
            .and_then(|value| value.pointer("/time/busy"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let idle = value
            .as_ref()
            .and_then(|value| value.pointer("/time/idle"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if busy > idle {
            return false;
        }
        if let Err(error) = store
            .mark_session_compacting(session, escape_types::now_millis())
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not mark the session busy for compaction");
            return false;
        }
        if let Err(error) = self
            .emit(
                session,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session),
                    status: SessionStatus::Busy,
                },
            )
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not publish busy status for compaction");
        }
        true
    }

    /// Clears the busy state a manual/observer compaction owned.
    ///
    /// A compaction is not an execution: the session's durable `outcome` (the
    /// result of the last completed execution) is preserved, never replaced by
    /// a compaction success or failure.
    pub(super) async fn end_compaction_activity(&self, session: &str, directory: &str, owns: bool) {
        if !owns {
            return;
        }
        let store = &self.inner.config.store;
        if let Err(error) = store
            .mark_session_compaction_idle(session, escape_types::now_millis())
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not clear the compaction busy state");
            return;
        }
        if let Err(error) = self
            .emit(
                session,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session),
                    status: SessionStatus::Idle,
                },
            )
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not publish idle status after compaction");
        }
    }

    pub(super) async fn session_directory(&self, session: &str) -> Option<String> {
        self.inner
            .config
            .store
            .get_session(session)
            .await
            .ok()
            .flatten()
            .and_then(|value| {
                value
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    }
}
