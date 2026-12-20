//! Execution dispatcher shared by scheduled ticks and manual `run_now`.

use escape_jobs::{next_cron_after_tz, next_every_due_ms, parse_duration_ms};
use escape_store::{AutomationRow, AutomationSettle};
use escape_types::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationAction, AutomationOutcome, AutomationRunCause,
    AutomationRunRecord, AutomationStatus, AutomationTrigger, MessageId, bound_automation_output,
    now_millis,
};

use super::error::AutomationError;
use super::service::AutomationService;
use super::{DISABLED_RETRY_MS, FAILED_RETRY_MS, LATE_AFTER_MS, prompt, shell};

pub(super) fn new_run_id() -> String {
    let id = MessageId::new().into_inner();
    let suffix = id.strip_prefix("msg_").unwrap_or(&id);
    format!("run_{suffix}")
}

/// Computes `(next_status, next_due_at)` after launching a run.
pub(super) fn next_schedule_after_launch(
    row: &AutomationRow,
    now_ms: i64,
    preserve_next_due: bool,
) -> Result<(AutomationStatus, Option<i64>), String> {
    if preserve_next_due {
        return Ok((row.status, row.next_due_at));
    }
    match &row.trigger {
        AutomationTrigger::At { .. } => Ok((AutomationStatus::Done, None)),
        AutomationTrigger::Every { every, .. } => {
            let every_ms = parse_duration_ms(every).map_err(|err| err.to_string())?;
            let every_i64 = i64::try_from(every_ms)
                .map_err(|_| "automation interval overflows i64".to_owned())?;
            let prev = row.next_due_at.unwrap_or(now_ms);
            Ok((
                AutomationStatus::Active,
                Some(next_every_due_ms(prev, every_i64, now_ms)),
            ))
        }
        AutomationTrigger::Cron { cron, .. } => {
            let next = next_cron_after_tz(cron, &row.tz, now_ms).map_err(|err| err.to_string())?;
            Ok((AutomationStatus::Active, Some(next)))
        }
        AutomationTrigger::Event { .. } => {
            Err("MCP event watch delivery is not supported yet".to_owned())
        }
    }
}

pub(super) fn launch_outcome(
    row: &AutomationRow,
    cause: AutomationRunCause,
    now_ms: i64,
) -> AutomationOutcome {
    let is_late = cause == AutomationRunCause::Scheduled
        && matches!(row.trigger, AutomationTrigger::At { .. })
        && row
            .next_due_at
            .is_some_and(|due| now_ms.saturating_sub(due) >= LATE_AFTER_MS);
    if is_late {
        AutomationOutcome::Late
    } else {
        AutomationOutcome::Fired
    }
}

pub(super) async fn execute_automation(
    service: &AutomationService,
    row: AutomationRow,
    cause: AutomationRunCause,
    preserve_next_due: bool,
    now_ms: i64,
) -> Result<(), AutomationError> {
    if row.expires_at.is_some_and(|exp| now_ms >= exp) {
        return settle_expired(service, &row, cause, now_ms).await;
    }
    if !service.enabled(&row.directory) {
        return settle_disabled(service, &row, cause, now_ms).await;
    }
    if row.trigger.is_event() {
        return settle_failure(
            service,
            &row,
            cause,
            now_ms,
            "MCP event watch delivery is not supported yet",
        )
        .await;
    }
    match &row.action {
        AutomationAction::Code { .. } => {
            settle_failure(
                service,
                &row,
                cause,
                now_ms,
                "Code Mode automations are not supported yet",
            )
            .await
        }
        AutomationAction::Prompt {
            prompt: text,
            to: target,
        } => {
            prompt::execute_prompt(
                service,
                &row,
                text,
                target,
                cause,
                preserve_next_due,
                now_ms,
            )
            .await
        }
        AutomationAction::Shell { command } => {
            shell::execute_shell(service, &row, command, cause, preserve_next_due, now_ms).await
        }
    }
}

async fn settle_expired(
    service: &AutomationService,
    row: &AutomationRow,
    cause: AutomationRunCause,
    now_ms: i64,
) -> Result<(), AutomationError> {
    let output = "Automation expired".to_owned();
    let settled = service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            false,
            AutomationSettle {
                status: AutomationStatus::Done,
                next_due_at: None,
                run_count: row.run_count,
                failures: row.failures,
                last_run_at: Some(now_ms),
                last_message_id: row.last_message_id.clone(),
                last_outcome: Some(AutomationOutcome::Expired),
                last_output: Some(output.clone()),
                retry_at: None,
                state: row.state.clone(),
                time_updated: now_ms,
            },
        )
        .await?;
    if !settled {
        return Ok(());
    }
    record_run_quietly(
        service,
        AutomationRunRecord {
            id: new_run_id(),
            automation_id: row.id.clone(),
            cause,
            started_at: now_ms,
            finished_at: Some(now_ms),
            duration_ms: Some(0),
            outcome: AutomationOutcome::Expired,
            output: Some(output),
            session_id: None,
            message_id: None,
            job_id: None,
        },
    )
    .await;
    service.emit_fired(
        row,
        AutomationOutcome::Expired,
        row.run_count,
        None,
        None,
        None,
    );
    if let Ok(Some(fresh)) = service.inner.store.get_automation(&row.id).await {
        service.emit_updated(&fresh, "settled");
    }
    Ok(())
}

async fn settle_disabled(
    service: &AutomationService,
    row: &AutomationRow,
    cause: AutomationRunCause,
    now_ms: i64,
) -> Result<(), AutomationError> {
    let output = "Automations are disabled for this directory".to_owned();
    let retry_at = now_ms.saturating_add(DISABLED_RETRY_MS);
    let settled = service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            false,
            AutomationSettle {
                status: row.status,
                next_due_at: row.next_due_at,
                run_count: row.run_count,
                failures: row.failures,
                last_run_at: Some(now_ms),
                last_message_id: row.last_message_id.clone(),
                last_outcome: Some(AutomationOutcome::Disabled),
                last_output: Some(output.clone()),
                retry_at: Some(retry_at),
                state: row.state.clone(),
                time_updated: now_ms,
            },
        )
        .await?;
    if !settled {
        return Ok(());
    }
    record_run_quietly(
        service,
        AutomationRunRecord {
            id: new_run_id(),
            automation_id: row.id.clone(),
            cause,
            started_at: now_ms,
            finished_at: Some(now_ms),
            duration_ms: Some(0),
            outcome: AutomationOutcome::Disabled,
            output: Some(output),
            session_id: None,
            message_id: None,
            job_id: None,
        },
    )
    .await;
    service.emit_fired(
        row,
        AutomationOutcome::Disabled,
        row.run_count,
        None,
        None,
        None,
    );
    if let Ok(Some(fresh)) = service.inner.store.get_automation(&row.id).await {
        service.emit_updated(&fresh, "settled");
    }
    Ok(())
}

pub(super) async fn settle_failure(
    service: &AutomationService,
    row: &AutomationRow,
    cause: AutomationRunCause,
    started_ms: i64,
    message: &str,
) -> Result<(), AutomationError> {
    let finished_ms = now_millis().max(started_ms);
    let bounded = bound_automation_output(message, AUTOMATION_MAX_OUTPUT_BYTES);
    let retry_at = finished_ms.saturating_add(FAILED_RETRY_MS);
    let settled = service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            false,
            AutomationSettle {
                status: row.status,
                next_due_at: row.next_due_at,
                run_count: row.run_count,
                failures: row.failures.saturating_add(1),
                last_run_at: Some(started_ms),
                last_message_id: row.last_message_id.clone(),
                last_outcome: Some(AutomationOutcome::Failed),
                last_output: Some(bounded.clone()),
                retry_at: Some(retry_at),
                state: row.state.clone(),
                time_updated: finished_ms,
            },
        )
        .await?;
    if !settled {
        return Ok(());
    }
    record_run_quietly(
        service,
        AutomationRunRecord {
            id: new_run_id(),
            automation_id: row.id.clone(),
            cause,
            started_at: started_ms,
            finished_at: Some(finished_ms),
            duration_ms: Some(finished_ms.saturating_sub(started_ms)),
            outcome: AutomationOutcome::Failed,
            output: Some(bounded),
            session_id: None,
            message_id: None,
            job_id: None,
        },
    )
    .await;
    service.emit_fired(
        row,
        AutomationOutcome::Failed,
        row.run_count,
        None,
        None,
        None,
    );
    if let Ok(Some(fresh)) = service.inner.store.get_automation(&row.id).await {
        service.emit_updated(&fresh, "settled");
    }
    Ok(())
}

pub(super) async fn record_run_quietly(service: &AutomationService, run: AutomationRunRecord) {
    if let Err(error) = service.inner.store.record_automation_run(run).await {
        tracing::warn!(error = %error, "failed to record automation run history");
    }
}
