use escape_store::NewMessage;
use escape_types::MessageId;
use escape_types::message::StructuredError;
use escape_types::payload::{CompactionTrigger, SessionCompactionFailed};
use serde_json::{Value, json};

use crate::runtime::{Runtime, RuntimeError};

use super::types::{CompactionRequest, event_reason};

pub(super) fn compaction_error_message(error: &RuntimeError) -> String {
    match error {
        RuntimeError::Cancelled => "compaction was cancelled".to_owned(),
        other => other.to_string(),
    }
}

pub(super) fn compaction_error_kind(error: &RuntimeError) -> &'static str {
    match error {
        RuntimeError::Cancelled | RuntimeError::Shutdown => "compaction.interrupted",
        _ => "CompactionError",
    }
}

fn build_failed_compaction_row(
    created: i64,
    reason: &str,
    trigger: CompactionTrigger,
    inbox_id: Option<&str>,
    error_kind: &str,
    message: &str,
) -> Value {
    let mut failed = json!({
        "time": {"created": created},
        "status": "failed",
        "reason": reason,
        "trigger": trigger,
        "error": {
            "type": error_kind,
            "message": message
        }
    });
    if let Some(inbox_id) = inbox_id {
        failed["inboxID"] = json!(inbox_id);
    }
    failed
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_compaction(
        &self,
        session: &str,
        directory: &str,
        request: CompactionRequest<'_>,
        id: &MessageId,
        created: i64,
        error_kind: &str,
        message: &str,
    ) -> Result<(), RuntimeError> {
        self.fail_compaction_with_usage(
            session, directory, request, id, created, error_kind, message, None, None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_compaction_with_usage(
        &self,
        session: &str,
        directory: &str,
        request: CompactionRequest<'_>,
        id: &MessageId,
        created: i64,
        error_kind: &str,
        message: &str,
        cost: Option<f64>,
        tokens: Option<escape_types::Tokens>,
    ) -> Result<(), RuntimeError> {
        let CompactionRequest {
            trigger, inbox_id, ..
        } = request;
        let reason = event_reason(trigger);
        let failed =
            build_failed_compaction_row(created, reason, trigger, inbox_id, error_kind, message);
        self.inner
            .config
            .store
            .update_message(session, id.as_str(), failed)
            .await?;
        self.emit_compaction_failed(
            session, directory, reason, trigger, inbox_id, id, error_kind, message, cost, tokens,
        )
        .await
    }

    pub(super) async fn record_prestart_compaction_failure(
        &self,
        session: &str,
        directory: Option<&str>,
        request: CompactionRequest<'_>,
        error_kind: &str,
        message: &str,
    ) -> Result<(), RuntimeError> {
        let created = escape_types::now_millis();
        let id = MessageId::new();
        let resolved_dir = match directory {
            Some(dir) if !dir.is_empty() => dir.to_owned(),
            _ => self.session_directory(session).await.unwrap_or_default(),
        };
        let CompactionRequest {
            trigger, inbox_id, ..
        } = request;
        let reason = event_reason(trigger);
        let failed =
            build_failed_compaction_row(created, reason, trigger, inbox_id, error_kind, message);
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "compaction".to_owned(),
                data: failed,
                time_created: created,
            })
            .await?;
        self.emit_compaction_failed(
            session,
            &resolved_dir,
            reason,
            trigger,
            inbox_id,
            &id,
            error_kind,
            message,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_compaction_failed(
        &self,
        session: &str,
        directory: &str,
        reason: &str,
        trigger: CompactionTrigger,
        inbox_id: Option<&str>,
        id: &MessageId,
        error_kind: &str,
        message: &str,
        cost: Option<f64>,
        tokens: Option<escape_types::Tokens>,
    ) -> Result<(), RuntimeError> {
        self.emit(
            session,
            directory,
            SessionCompactionFailed {
                session_id: Runtime::session_id(session),
                reason: reason.to_owned(),
                error: StructuredError::new(error_kind, message),
                input_id: Some(id.clone()),
                cost,
                tokens,
                inbox_id: inbox_id.map(|id| MessageId::from_wire(id.to_owned())),
                trigger: Some(trigger),
            },
        )
        .await?;
        Ok(())
    }
}
