use escape_store::{
    AutomationRow, AutomationSettle, Delivery, NewInbox, NewSession, NewSessionTree,
};
use escape_types::{
    AutomationOutcome, AutomationRunCause, AutomationRunRecord, AutomationStatus, AutomationTarget,
    MessageId, SessionId, SessionInfo, SessionTarget, SubagentTarget, automation_run_session_id,
    now_millis,
};
use serde_json::{Value, json};

use super::error::AutomationError;
use super::runner::{
    launch_outcome, new_run_id, next_schedule_after_launch, record_run_quietly, settle_failure,
};
use super::service::AutomationService;

pub(super) async fn execute_prompt(
    service: &AutomationService,
    row: &AutomationRow,
    prompt_text: &str,
    target: &AutomationTarget,
    cause: AutomationRunCause,
    preserve_next_due: bool,
    started_ms: i64,
) -> Result<(), AutomationError> {
    match target {
        AutomationTarget::Session(SessionTarget { session }) => {
            execute_session_prompt(
                service,
                row,
                prompt_text,
                session,
                cause,
                preserve_next_due,
                started_ms,
            )
            .await
        }
        AutomationTarget::Subagent(SubagentTarget { subagent, model }) => {
            execute_subagent_prompt(
                service,
                row,
                prompt_text,
                subagent,
                model.as_deref(),
                cause,
                preserve_next_due,
                started_ms,
            )
            .await
        }
    }
}

struct PromptSettlement {
    status: AutomationStatus,
    next_due_at: Option<i64>,
    run_count: u64,
    outcome: AutomationOutcome,
    output: String,
    target_session: SessionId,
    message_id: MessageId,
}

async fn settle_and_record_prompt(
    service: &AutomationService,
    row: &AutomationRow,
    cause: AutomationRunCause,
    started_ms: i64,
    even_if_paused: bool,
    settlement: PromptSettlement,
) -> Result<(), AutomationError> {
    let finished_ms = now_millis().max(started_ms);
    let settled = service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            even_if_paused,
            AutomationSettle {
                status: settlement.status,
                next_due_at: settlement.next_due_at,
                run_count: settlement.run_count,
                failures: 0,
                last_run_at: Some(started_ms),
                last_message_id: Some(settlement.message_id.clone()),
                last_outcome: Some(settlement.outcome),
                last_output: Some(settlement.output.clone()),
                retry_at: None,
                state: row.state.clone(),
                time_updated: finished_ms,
            },
        )
        .await?;
    if settled {
        record_run_quietly(
            service,
            AutomationRunRecord {
                id: new_run_id(),
                automation_id: row.id.clone(),
                cause,
                started_at: started_ms,
                finished_at: Some(finished_ms),
                duration_ms: Some(finished_ms.saturating_sub(started_ms)),
                outcome: settlement.outcome,
                output: Some(settlement.output),
                session_id: Some(settlement.target_session.clone()),
                message_id: Some(settlement.message_id.clone()),
                job_id: None,
            },
        )
        .await;
        service.emit_fired(
            row,
            settlement.outcome,
            settlement.run_count,
            Some(settlement.target_session.clone()),
            Some(settlement.message_id),
            None,
        );
        if let Ok(Some(fresh)) = service.inner.store.get_automation(&row.id).await {
            service.emit_updated(&fresh, "settled");
        }
    }
    if let Err(error) = service
        .inner
        .runtime
        .notify(settlement.target_session.as_str())
        .await
    {
        tracing::warn!(
            automation = %row.id,
            session = %settlement.target_session,
            error = %error,
            "failed to wake session after enqueueing automation prompt"
        );
    }
    Ok(())
}

async fn has_pending_inbox_message(
    service: &AutomationService,
    session: &SessionId,
    message_id: &MessageId,
) -> Result<bool, AutomationError> {
    let inbox = service.inner.store.list_inbox(session.as_str()).await?;
    Ok(inbox
        .iter()
        .any(|item| item.get("id").and_then(Value::as_str) == Some(message_id.as_str())))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Internal claim wrapper forwarding settle_automation fields."
)]
async fn claim_prompt_run(
    service: &AutomationService,
    row: &AutomationRow,
    status: AutomationStatus,
    next_due_at: Option<i64>,
    run_count: u64,
    outcome: AutomationOutcome,
    target_session: &SessionId,
    message_id: &MessageId,
    started_ms: i64,
) -> Result<bool, AutomationError> {
    service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            false,
            AutomationSettle {
                status,
                next_due_at,
                run_count,
                failures: 0,
                last_run_at: Some(started_ms),
                last_message_id: Some(message_id.clone()),
                last_outcome: Some(outcome),
                last_output: Some(format!("Dispatching prompt to session {target_session}")),
                retry_at: None,
                state: row.state.clone(),
                time_updated: started_ms,
            },
        )
        .await
        .map_err(Into::into)
}

async fn record_claimed_prompt_failure(
    service: &AutomationService,
    row: &AutomationRow,
    claimed_status: AutomationStatus,
    claimed_run_count: u64,
    cause: AutomationRunCause,
    started_ms: i64,
    message: &str,
) -> Result<(), AutomationError> {
    let mut claimed = row.clone();
    claimed.status = claimed_status;
    claimed.run_count = claimed_run_count;
    settle_failure(service, &claimed, cause, started_ms, message).await
}

async fn execute_session_prompt(
    service: &AutomationService,
    row: &AutomationRow,
    prompt_text: &str,
    target_session: &SessionId,
    cause: AutomationRunCause,
    preserve_next_due: bool,
    started_ms: i64,
) -> Result<(), AutomationError> {
    let (next_status, next_due_at) =
        match next_schedule_after_launch(row, started_ms, preserve_next_due) {
            Ok(pair) => pair,
            Err(err) => return settle_failure(service, row, cause, started_ms, &err).await,
        };

    // Coalesce when the previous prompt enqueued by this automation is still pending.
    if let Some(last_msg_id) = row.last_message_id.as_ref()
        && has_pending_inbox_message(service, target_session, last_msg_id).await?
    {
        return settle_and_record_prompt(
            service,
            row,
            cause,
            started_ms,
            false,
            PromptSettlement {
                status: next_status,
                next_due_at,
                run_count: row.run_count,
                outcome: AutomationOutcome::Skipped,
                output: "Skipped: previous automation prompt is still pending".to_owned(),
                target_session: target_session.clone(),
                message_id: last_msg_id.clone(),
            },
        )
        .await;
    }

    if service
        .inner
        .store
        .get_session(target_session.as_str())
        .await?
        .is_none()
    {
        return settle_failure(
            service,
            row,
            cause,
            started_ms,
            &format!("target session not found: {target_session}"),
        )
        .await;
    }

    let msg_id = MessageId::new();
    let next_run = row.run_count.saturating_add(1);
    let outcome = launch_outcome(row, cause, started_ms);
    // Keep one-shot `at` rows `active` (with `next_due_at = None`) until the
    // final settle call below, because `settle_automation` refuses `status = 'done'`.
    let claim_status = if next_status == AutomationStatus::Done {
        AutomationStatus::Active
    } else {
        next_status
    };
    if !claim_prompt_run(
        service,
        row,
        claim_status,
        next_due_at,
        next_run,
        outcome,
        target_session,
        &msg_id,
        started_ms,
    )
    .await?
    {
        return Ok(());
    }

    let payload = json!({
        "text": prompt_text,
        "metadata": {
            "source": "automation",
            "automationID": row.id.as_str(),
            "automationName": row.name,
            "cause": cause.as_str(),
        },
    });
    if let Err(error) = enqueue_prompt(service, target_session, &msg_id, payload).await {
        return record_claimed_prompt_failure(
            service,
            row,
            claim_status,
            next_run,
            cause,
            started_ms,
            &format!("failed to enqueue prompt: {error}"),
        )
        .await;
    }

    let mut claimed = row.clone();
    claimed.status = claim_status;
    claimed.run_count = next_run;
    let final_status = match service.inner.store.get_automation(&row.id).await? {
        Some(fresh) if fresh.status == AutomationStatus::Paused => AutomationStatus::Paused,
        _ => next_status,
    };
    let final_next_due = if final_status == AutomationStatus::Paused {
        None
    } else {
        next_due_at
    };
    settle_and_record_prompt(
        service,
        &claimed,
        cause,
        started_ms,
        true,
        PromptSettlement {
            status: final_status,
            next_due_at: final_next_due,
            run_count: next_run,
            outcome,
            output: format!("Queued prompt for session {target_session}"),
            target_session: target_session.clone(),
            message_id: msg_id,
        },
    )
    .await
}
