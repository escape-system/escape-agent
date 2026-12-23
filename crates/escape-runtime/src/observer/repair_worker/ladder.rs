use escape_observer::RepairOutcome;
use escape_store::{Delivery, MessageQuery, NewInbox, Order};
use escape_types::{MessageId, now_millis};
use serde_json::{Map, Value, json};

use crate::runtime::{Runtime, RuntimeError};

use super::{applied, refused, stale};

fn observer_note_text(label: &str, text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        format!("[observer {label}]")
    } else if trimmed.starts_with("[observer") {
        trimmed.to_owned()
    } else {
        format!("[observer {label}] {trimmed}")
    }
}

impl Runtime {
    /// Enqueue one durable `observer` inbox row, deduplicated against an
    /// identical pending note for the same repair kind.
    pub(super) async fn deliver_observer_note(
        &self,
        session: &str,
        root: &str,
        text: &str,
        delivery: Delivery,
        repair: &str,
        extra: Option<Map<String, Value>>,
    ) -> Result<bool, RuntimeError> {
        let pending = self.inner.config.store.list_inbox(session).await?;
        let is_duplicate = |item: &Value| -> bool {
            if let Some(item_type) = item.get("type").and_then(Value::as_str)
                && !matches!(item_type, "observer" | "synthetic")
            {
                return false;
            }
            let payload = item.get("payload").unwrap_or(item);
            let same_repair =
                payload.pointer("/metadata/repair").and_then(Value::as_str) == Some(repair);
            let same_observer = payload
                .pointer("/metadata/observer")
                .and_then(Value::as_bool)
                == Some(true);
            let same_extra = extra.as_ref().is_none_or(|extra| {
                extra
                    .iter()
                    .all(|(key, value)| payload.pointer(&format!("/metadata/{key}")) == Some(value))
            });
            // Deduplicate pending `notify`/`steer` by `(repair, target/callID)`
            // rather than exact text so rephrased LLM reasons never spam the
            // inbox for the same stalled call.
            if matches!(repair, "notify" | "steer") {
                return same_repair && same_observer && same_extra;
            }
            let same_text = payload.get("text").and_then(Value::as_str) == Some(text);
            same_text && same_repair && same_observer && same_extra
        };
        // Free-text ladder steps (`notify`, `steer`) only deduplicate against
        // still-pending inbox items so legitimate repeat nudges in later epochs
        // are not refused. Keyed `requeue` rows also check recent materialized
        // messages so repeating `retry_tool`/`requeue` for the same tool call
        // stays idempotent after inbox promotion.
        let mut duplicate = pending.iter().any(&is_duplicate);
        if !duplicate && repair == "requeue" {
            let recent = self
                .inner
                .config
                .store
                .list_messages(MessageQuery {
                    session_id: session.to_owned(),
                    limit: 100,
                    order: Order::Desc,
                    cursor: None,
                    kind: None,
                })
                .await?;
            duplicate = recent.items.iter().any(is_duplicate);
        }
        if duplicate {
            return Ok(false);
        }
        let mut metadata = Map::new();
        metadata.insert("observer".to_owned(), json!(true));
        metadata.insert("target".to_owned(), json!(root));
        metadata.insert("sessionID".to_owned(), json!(session));
        metadata.insert("repair".to_owned(), json!(repair));
        if let Some(extra) = extra {
            for (key, value) in extra {
                metadata.insert(key, value);
            }
        }
        let payload = json!({
            "text": text,
            "metadata": Value::Object(metadata),
            "time": { "created": now_millis() },
        });
        self.enqueue_and_emit(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: session.to_owned(),
            kind: "observer".to_owned(),
            payload,
            delivery,
        })
        .await?;
        if matches!(delivery, Delivery::Steer) {
            self.notify_local(session).await?;
        }
        Ok(true)
    }

    /// Ladder step 1: durable observer note delivered at the next step boundary,
    /// without interruption.
    pub(super) async fn apply_notify(
        &self,
        target: &str,
        text: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let Some(resolved) = self.resolve_repair_target(target).await? else {
            return Ok(refused(format!("notify skipped: unknown target {target}")));
        };
        if let Some(call_id) = resolved.call_id.as_deref()
            && call_id == target
            && let Some(engine) = self.observer()
            && engine
                .registry()
                .strip(call_id)
                .is_some_and(|s| s.state != escape_observer::StripState::Running)
        {
            return Ok(stale(format!(
                "notify skipped: tool call {call_id} already settled"
            )));
        }
        let body = observer_note_text("notify", text);
        let mut extra = Map::new();
        if let Some(call_id) = &resolved.call_id {
            extra.insert("callID".to_owned(), Value::String(call_id.clone()));
        }
        let staged = self
            .deliver_observer_note(
                &resolved.session_id,
                &resolved.root_id,
                &body,
                Delivery::Steer,
                "notify",
                (!extra.is_empty()).then_some(extra),
            )
            .await?;
        if !staged {
            return Ok(stale(format!(
                "notify skipped: an observer notify is already pending for {}",
                resolved.session_id
            )));
        }
        self.record_ladder_attempt(&resolved.keys);
        Ok(applied(format!(
            "delivered observer notify to {}",
            resolved.session_id
        )))
    }

    /// Ladder step 2: steer guidance at the next step boundary.
    pub(super) async fn apply_steer(
        &self,
        target: &str,
        text: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let Some(resolved) = self.resolve_repair_target(target).await? else {
            return Ok(refused(format!("steer skipped: unknown target {target}")));
        };
        if let Some(call_id) = resolved.call_id.as_deref()
            && call_id == target
            && let Some(engine) = self.observer()
            && engine
                .registry()
                .strip(call_id)
                .is_some_and(|s| s.state != escape_observer::StripState::Running)
        {
            return Ok(stale(format!(
                "steer skipped: tool call {call_id} already settled"
            )));
        }
        let body = observer_note_text("steer", text);
        let mut extra = Map::new();
        if let Some(call_id) = &resolved.call_id {
            extra.insert("callID".to_owned(), Value::String(call_id.clone()));
        }
        let staged = self
            .deliver_observer_note(
                &resolved.session_id,
                &resolved.root_id,
                &body,
                Delivery::Steer,
                "steer",
                (!extra.is_empty()).then_some(extra),
            )
            .await?;
        if !staged {
            return Ok(stale(format!(
                "steer skipped: an observer steer is already pending for {}",
                resolved.session_id
            )));
        }
        self.record_ladder_attempt(&resolved.keys);
        Ok(applied(format!(
            "queued observer steer for {}",
            resolved.session_id
        )))
    }

    /// Ladder step 4: durable checkpoint (`observer.repair`) and await commit.
    pub(super) async fn apply_checkpoint(
        &self,
        target: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let Some(resolved) = self.resolve_repair_target(target).await? else {
            return Ok(refused(format!(
                "checkpoint skipped: unknown target {target}"
            )));
        };
        let step = self
            .current_step(&resolved.session_id)
            .filter(|step| *step > 0);
        match self
            .write_checkpoint(&resolved.session_id, "observer.repair", step)
            .await
        {
            Ok(info) => {
                self.record_ladder_attempt(&resolved.keys);
                Ok(applied(format!(
                    "wrote checkpoint {} for {}",
                    info.id.as_str(),
                    resolved.session_id
                )))
            }
            Err(error) => Ok(refused(format!(
                "checkpoint skipped for {}: {error}",
                resolved.session_id
            ))),
        }
    }
}
