use escape_store::{Delivery, MessageQuery, NewInbox, Order};
use escape_types::{MessageId, now_millis};
use serde_json::{Value, json};

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Enqueue an observer synthetic message and notify its session.
    ///
    /// Returns whether a new row was queued: `false` means an observer
    /// synthetic was already pending and this call dropped a duplicate, so the
    /// caller must not report that it delivered anything.
    pub(crate) async fn observer_synthetic(
        &self,
        session: &str,
        text: &str,
        root: &str,
    ) -> Result<bool, RuntimeError> {
        if let Ok(pending) = self.inner.config.store.list_inbox(session).await {
            let already_pending = pending.iter().any(|item| {
                let is_obs = matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("synthetic" | "observer")
                ) && item
                    .pointer("/payload/metadata/observer")
                    .and_then(Value::as_bool)
                    == Some(true);
                if !is_obs {
                    return false;
                }
                let payload = item.get("payload").unwrap_or(item);
                let same_target =
                    payload.pointer("/metadata/target").and_then(Value::as_str) == Some(root);
                let same_repair = payload
                    .pointer("/metadata/repair")
                    .and_then(Value::as_str)
                    .is_none();
                let same_text = payload.get("text").and_then(Value::as_str) == Some(text);
                same_target && same_repair && same_text
            });
            if already_pending {
                tracing::debug!(
                    session = %session,
                    "identical observer synthetic already pending in inbox; dropping duplicate"
                );
                return Ok(false);
            }
        }
        self.observer_synthetic_force(session, text, root).await?;
        Ok(true)
    }

    /// Unconditionally enqueue an observer synthetic message and wake `session`
    /// (used by `restart_subagent` after interrupting a child so a stale pending
    /// nudge cannot prevent the child from restarting).
    pub(super) async fn observer_synthetic_force(
        &self,
        session: &str,
        text: &str,
        root: &str,
    ) -> Result<(), RuntimeError> {
        let payload = json!({
            "text": text,
            "metadata": { "observer": true, "target": root, "sessionID": session },
            "time": { "created": now_millis() },
        });
        self.enqueue_and_emit(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: session.to_owned(),
            kind: "synthetic".to_owned(),
            payload,
            delivery: Delivery::Steer,
        })
        .await?;
        self.notify_local(session).await?;
        Ok(())
    }

    pub(super) async fn observer_compaction(
        &self,
        session: &str,
        note: Option<&str>,
    ) -> Result<(), RuntimeError> {
        let mut payload = serde_json::Map::new();
        payload.insert("time".to_owned(), json!({ "created": now_millis() }));
        payload.insert("status".to_owned(), Value::String("pending".to_owned()));
        payload.insert("reason".to_owned(), Value::String("observer".to_owned()));
        if let Some(note) = note {
            payload.insert("note".to_owned(), Value::String(note.to_owned()));
        }
        self.enqueue_and_emit(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: session.to_owned(),
            kind: "compaction".to_owned(),
            payload: Value::Object(payload),
            delivery: Delivery::Queue,
        })
        .await?;
        self.notify_local(session).await
    }

    /// Whether a `compaction` inbox row is already waiting for the actor.
    pub(super) async fn pending_compaction(&self, session: &str) -> Result<bool, RuntimeError> {
        let items = self.inner.config.store.list_inbox(session).await?;
        Ok(items
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some("compaction")))
    }

    /// Text of the first/last message of `kind` in a session's transcript.
    pub(super) async fn session_text(
        &self,
        session: &str,
        kind: &str,
        order: Order,
    ) -> Result<Option<String>, RuntimeError> {
        let page = self
            .inner
            .config
            .store
            .list_messages(MessageQuery {
                session_id: session.to_owned(),
                limit: 1,
                order,
                cursor: None,
                kind: Some(kind.to_owned()),
            })
            .await?;
        Ok(page
            .items
            .first()
            .and_then(|message| message.get("text"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// Latest real prompt text in a session's transcript, skipping legacy
    /// `<job-completed>` / `[Scheduled Job` synthetic-in-user rows and
    /// cancelled rows. Falls back to the latest `synthetic` row written by
    /// `subagent` dispatch (`metadata.source == "subagent"`).
    pub(super) async fn latest_wave_prompt(
        &self,
        session: &str,
    ) -> Result<Option<String>, RuntimeError> {
        let is_legacy_job_row = |text: &str| {
            let trimmed = text.trim_start();
            trimmed.starts_with("<job-completed") || trimmed.starts_with("[Scheduled Job")
        };
        let is_cancelled =
            |msg: &Value| msg.pointer("/metadata/cancelled").and_then(Value::as_bool) == Some(true);
        let users = self
            .inner
            .config
            .store
            .list_messages(MessageQuery {
                session_id: session.to_owned(),
                limit: 32,
                order: Order::Desc,
                cursor: None,
                kind: Some("user".to_owned()),
            })
            .await?;
        if let Some(text) = users.items.iter().find_map(|message| {
            if is_cancelled(message) {
                return None;
            }
            message
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty() && !is_legacy_job_row(text))
                .map(str::to_owned)
        }) {
            return Ok(Some(text));
        }
        let synthetics = self
            .inner
            .config
            .store
            .list_messages(MessageQuery {
                session_id: session.to_owned(),
                limit: 32,
                order: Order::Desc,
                cursor: None,
                kind: Some("synthetic".to_owned()),
            })
            .await?;
        Ok(synthetics.items.iter().find_map(|message| {
            if is_cancelled(message) {
                return None;
            }
            if message.pointer("/metadata/source").and_then(Value::as_str) != Some("subagent") {
                return None;
            }
            message
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
        }))
    }

    /// Root session that owns `session` (the session itself when unknown).
    pub(super) async fn session_root(&self, session: &str) -> Result<String, RuntimeError> {
        Ok(match self.inner.config.store.session_node(session).await? {
            Some(node) => node.root_id,
            None => session.to_owned(),
        })
    }

    /// Whether the session has input the runner would deliver.
    ///
    /// Queued observer notes (stored as `"observer"` or normalized to
    /// `"synthetic"` with `metadata.observer == true`) are excluded so an
    /// earlier non-interrupting observer note never permanently blocks `repost`.
    pub(super) async fn has_pending_deliverable(
        &self,
        session: &str,
    ) -> Result<bool, RuntimeError> {
        let items = self.inner.config.store.list_inbox(session).await?;
        Ok(items.iter().any(|item| {
            let is_observer = item
                .pointer("/payload/metadata/observer")
                .and_then(Value::as_bool)
                == Some(true);
            !is_observer
                && matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("user" | "synthetic" | "peer" | "compaction")
                )
        }))
    }

    /// `step_budget.extension_steps` from the merged config.
    pub(super) fn configured_extension_steps(&self) -> u32 {
        let policy =
            crate::turn::budget::BudgetPolicy::from_merged(&self.inner.config.config.merged());
        u32::try_from(policy.extension_steps).unwrap_or(15)
    }

    /// `observer.escalation_model` from the merged config, when set.
    pub(super) fn configured_escalation_model(&self) -> Option<String> {
        self.inner
            .config
            .config
            .merged()
            .pointer("/observer/escalation_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
    }
}
