//! Shell automation execution via `escape-jobs` (`JobKind::Command`).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use escape_jobs::{Job, JobKind, JobService, JobState, JobWatch, NewJob, classify};
use escape_store::{AutomationRow, AutomationSettle};
use escape_types::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationOutcome, AutomationRunCause, AutomationRunRecord,
    AutomationStatus, bound_automation_output, now_millis,
};
use serde_json::{Map, Value};

use super::FAILED_RETRY_MS;
use super::error::AutomationError;
use super::runner::{
    launch_outcome, new_run_id, next_schedule_after_launch, record_run_quietly, settle_failure,
};
use super::service::AutomationService;

fn state_with_running_job(base: Option<&Value>, job_id: Option<&str>) -> Option<Value> {
    let mut map = match base {
        Some(Value::Object(existing)) => existing.clone(),
        _ => Map::new(),
    };
    match job_id {
        Some(id) => {
            map.insert("runningJobID".to_owned(), Value::String(id.to_owned()));
        }
        None => {
            map.remove("runningJobID");
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn running_job_id(row: &AutomationRow) -> Option<String> {
    row.state
        .as_ref()
        .and_then(|s| s.get("runningJobID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            row.last_output
                .as_deref()
                .and_then(|text| text.strip_prefix("Running job "))
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
}

pub(super) async fn execute_shell(
    service: &AutomationService,
    row: &AutomationRow,
    command: &str,
    cause: AutomationRunCause,
    preserve_next_due: bool,
    started_ms: i64,
) -> Result<(), AutomationError> {
    let Some(jobs) = service.job_service() else {
        return settle_failure(service, row, cause, started_ms, "Job service unavailable").await;
    };
    let (target_status, next_due_at) =
        match next_schedule_after_launch(row, started_ms, preserve_next_due) {
            Ok(pair) => pair,
            Err(err) => return settle_failure(service, row, cause, started_ms, &err).await,
        };

    // Keep one-shot `at` automations `active` (with `next_due_at = None`) until
    // the job completes so `settle_automation(..., even_if_paused: true)` can
    // still persist the exit code and output tail without double-firing.
    let launch_status = if target_status == AutomationStatus::Done {
        AutomationStatus::Active
    } else {
        target_status
    };
    let launch_run_count = row.run_count.saturating_add(1);
    let launch_out = launch_outcome(row, cause, started_ms);
    let inflight_guard = service.begin_inflight(&row.id);

    // Claim `run_count` via CAS BEFORE enqueueing the shell job so concurrent
    // ticks/manual triggers cannot spawn duplicate jobs.
    let claimed = service
        .inner
        .store
        .settle_automation(
            &row.id,
            row.run_count,
            false,
            AutomationSettle {
                status: launch_status,
                next_due_at,
                run_count: launch_run_count,
                failures: row.failures,
                last_run_at: Some(started_ms),
                last_message_id: row.last_message_id.clone(),
                last_outcome: Some(launch_out),
                last_output: Some("Starting job".to_owned()),
                retry_at: None,
                state: row.state.clone(),
                time_updated: started_ms,
            },
        )
        .await?;
    if !claimed {
        drop(inflight_guard);
        return Ok(());
    }

    let job_id = match enqueue_shell_job(&jobs, row, command).await {
        Ok(id) => id,
        Err(error) => {
            drop(inflight_guard);
            let mut claimed_row = row.clone();
            claimed_row.run_count = launch_run_count;
            return settle_failure(
                service,
                &claimed_row,
                cause,
                started_ms,
                &format!("failed to enqueue shell job: {error}"),
            )
            .await;
        }
    };

    // Subscribe immediately after enqueue so fast jobs cannot slip past.
    let watch = jobs.watch(&job_id).await.ok();
    let updated_state = state_with_running_job(row.state.as_ref(), Some(&job_id));
    let _ = service
        .inner
        .store
        .settle_automation(
            &row.id,
            launch_run_count,
            true,
            AutomationSettle {
                status: launch_status,
                next_due_at,
                run_count: launch_run_count,
                failures: row.failures,
                last_run_at: Some(started_ms),
                last_message_id: row.last_message_id.clone(),
                last_outcome: Some(launch_out),
                last_output: Some(format!("Running job {job_id}")),
                retry_at: None,
                state: updated_state.clone(),
                time_updated: started_ms,
            },
        )
        .await;
    if let Ok(Some(fresh)) = service.inner.store.get_automation(&row.id).await {
        service.emit_updated(&fresh, "started");
    }

    let service_bg = service.clone();
    let mut row_bg = row.clone();
    row_bg.state = updated_state;
    tokio::spawn(async move {
        let _guard = inflight_guard;
        let Some(terminal) = wait_terminal_job(&service_bg, &jobs, &job_id, watch).await else {
            return;
        };
        finalize_shell_job(
            &service_bg,
            &row_bg,
            launch_run_count,
            target_status,
            cause,
            started_ms,
            &job_id,
            terminal,
            launch_out,
        )
        .await;
    });
    Ok(())
}

/// Reattaches watchers for shell automations whose running job id (persisted in
/// `state.runningJobID`, with legacy `"Running job job_..."` fallback) was left
/// active across a server restart or self-update so one-shot `at` automations
/// never strand permanently.
pub(super) async fn recover_inflight_shell_automations(service: &AutomationService) {
    let Some(jobs) = service.job_service() else {
        return;
    };
    let Ok(rows) = service.inner.store.list_automations(None, None, None).await else {
        return;
    };
    for row in rows {
        if row.status != AutomationStatus::Active {
            continue;
        }
        let Some(job_id) = running_job_id(&row) else {
            continue;
        };
        let target_status = if row.next_due_at.is_none() {
            AutomationStatus::Done
        } else {
            row.status
        };
        let started_ms = row.last_run_at.unwrap_or(row.time_updated);
        let launch_out = row.last_outcome.unwrap_or(AutomationOutcome::Fired);
        let watch = jobs.watch(&job_id).await.ok();
        let inflight_guard = service.begin_inflight(&row.id);
        let service_bg = service.clone();
        let jobs_bg = jobs.clone();
        let row_bg = row.clone();
        tokio::spawn(async move {
            let _guard = inflight_guard;
            let Some(terminal) = wait_terminal_job(&service_bg, &jobs_bg, &job_id, watch).await
            else {
                return;
            };
            finalize_shell_job(
                &service_bg,
                &row_bg,
                row_bg.run_count,
                target_status,
                AutomationRunCause::Scheduled,
                started_ms,
                &job_id,
                terminal,
                launch_out,
            )
            .await;
        });
    }
}

async fn enqueue_shell_job(
    jobs: &JobService,
    row: &AutomationRow,
    command: &str,
) -> Result<String, escape_jobs::JobError> {
    let cwd = PathBuf::from(&row.directory);
    let lane = classify(command, &cwd).map_or_else(|| "default".to_owned(), |req| req.lane);
    jobs.enqueue(
        lane,
        NewJob {
            kind: JobKind::Command,
            command: command.to_owned(),
            cwd,
            priority: 0,
            owner_session: row.session_id.as_ref().map(|sid| sid.as_str().to_owned()),
            notify_session_id: None,
            notify_on_finish: false,
            prompt: None,
            reason: None,
            label: Some(format!("automation:{}", row.id.as_str())),
            tree_rev: None,
            depends_on: Vec::new(),
            hold: false,
            schedule: None,
        },
    )
    .await
}

/// Returns `None` when shutdown interrupted the watcher (leaving the durable
/// row intact for post-restart recovery instead of marking it `Failed`).
async fn wait_terminal_job(
    service: &AutomationService,
    jobs: &JobService,
    job_id: &str,
    watch: Option<JobWatch>,
) -> Option<Option<Job>> {
    let shutdown = service.shutdown_token();
    if let Some(mut watch) = watch {
        if watch.current().state.is_terminal() {
            return Some(Some(watch.snapshot()));
        }
        loop {
            let next = if let Some(ref token) = shutdown {
                tokio::select! {
                    biased;
                    () = token.cancelled() => return None,
                    changed = watch.changed() => changed,
                }
            } else {
                watch.changed().await
            };
            match next {
                Some(job) if job.state.is_terminal() => return Some(Some(job)),
                Some(_) => {}
                None => break,
            }
        }
    }
    if service.is_shutting_down() {
        return None;
    }
    Some(jobs.job(job_id).await)
}

#[allow(clippy::too_many_arguments)]
async fn finalize_shell_job(
    service: &AutomationService,
    snapshot: &AutomationRow,
    launch_run_count: u64,
    target_status: AutomationStatus,
    cause: AutomationRunCause,
    started_ms: i64,
    job_id: &str,
    terminal: Option<Job>,
    launch_out: AutomationOutcome,
) {
    let finished_ms = now_millis().max(started_ms);
    let (outcome, succeeded, output) = match terminal {
        Some(job) => format_terminal_job(&job, launch_out),
        None => (
            AutomationOutcome::Failed,
            false,
            format!("Job {job_id} disappeared before completing"),
        ),
    };
    let output = bound_automation_output(&output, AUTOMATION_MAX_OUTPUT_BYTES);

    record_run_quietly(
        service,
        AutomationRunRecord {
            id: new_run_id(),
            automation_id: snapshot.id.clone(),
            cause,
            started_at: started_ms,
            finished_at: Some(finished_ms),
            duration_ms: Some(finished_ms.saturating_sub(started_ms)),
            outcome,
            output: Some(output.clone()),
            session_id: None,
            message_id: None,
            job_id: Some(job_id.to_owned()),
        },
    )
    .await;

    let current = match service.inner.store.get_automation(&snapshot.id).await {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(automation = %snapshot.id, error = %error, "failed to reload automation after shell job");
            return;
        }
    };
    // Never clobber a newer run.
    if current.run_count != launch_run_count {
        return;
    }

    let (next_status, next_due_at, failures, retry_at) =
        compute_shell_post_state(&current, target_status, succeeded, finished_ms);
    let cleared_state = state_with_running_job(current.state.as_ref(), None);

    match service
        .inner
        .store
        .settle_automation(
            &snapshot.id,
            launch_run_count,
            true,
            AutomationSettle {
                status: next_status,
                next_due_at,
                run_count: launch_run_count,
                failures,
                last_run_at: Some(started_ms),
                last_message_id: current.last_message_id.clone(),
                last_outcome: Some(outcome),
                last_output: Some(output),
                retry_at,
                state: cleared_state,
                time_updated: finished_ms,
            },
        )
        .await
    {
        Ok(true) => {
            service.emit_fired(
                &current,
                outcome,
                launch_run_count,
                None,
                None,
                Some(job_id.to_owned()),
            );
            if let Ok(Some(fresh)) = service.inner.store.get_automation(&snapshot.id).await {
                service.emit_updated(&fresh, "settled");
            }
            service.wake();
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(automation = %snapshot.id, error = %error, "failed to settle automation after shell job");
        }
    }
}

fn compute_shell_post_state(
    current: &AutomationRow,
    target_status: AutomationStatus,
    succeeded: bool,
    finished_ms: i64,
) -> (AutomationStatus, Option<i64>, u64, Option<i64>) {
    if current.status == AutomationStatus::Paused {
        // Preserve paused state and schedule cleared by pause().
        (AutomationStatus::Paused, None, current.failures, None)
    } else if target_status == AutomationStatus::Done {
        let failures = if succeeded {
            0
        } else {
            current.failures.saturating_add(1)
        };
        (AutomationStatus::Done, None, failures, None)
    } else if succeeded {
        (current.status, current.next_due_at, 0, None)
    } else {
        (
            current.status,
            current.next_due_at,
            current.failures.saturating_add(1),
            Some(finished_ms.saturating_add(FAILED_RETRY_MS)),
        )
    }
}

fn format_terminal_job(
    job: &Job,
    launch_out: AutomationOutcome,
) -> (AutomationOutcome, bool, String) {
    let tail = job
        .output_path
        .as_deref()
        .and_then(|path| read_tail_bytes(path, AUTOMATION_MAX_OUTPUT_BYTES).ok())
        .unwrap_or_default();
    let tail = tail.trim_end();
    match &job.state {
        JobState::Succeeded { exit } => {
            let suffix = format!("Exit code: {exit}");
            let body = join_output_with_suffix(tail, &suffix);
            (launch_out, true, body)
        }
        JobState::Failed { exit, message } => {
            let suffix = if message.trim().is_empty() {
                format!("Exit code: {exit}")
            } else {
                format!("{}\nExit code: {exit}", message.trim())
            };
            let body = join_output_with_suffix(tail, &suffix);
            (AutomationOutcome::Failed, false, body)
        }
        JobState::Cancelled => {
            let body = join_output_with_suffix(tail, "Job cancelled");
            (AutomationOutcome::Failed, false, body)
        }
        JobState::Merged { target_id } => {
            let suffix = format!("Job merged into {target_id}");
            let body = join_output_with_suffix(tail, &suffix);
            (AutomationOutcome::Failed, false, body)
        }
        _ => (
            AutomationOutcome::Failed,
            false,
            format!(
                "Job {} ended in unexpected state {}",
                job.id,
                job.state.label()
            ),
        ),
    }
}

fn join_output_with_suffix(tail: &str, suffix: &str) -> String {
    if tail.is_empty() {
        return suffix.to_owned();
    }
    let reserve = suffix.len().saturating_add(1);
    let budget = AUTOMATION_MAX_OUTPUT_BYTES.saturating_sub(reserve);
    let trimmed = bound_automation_output(tail, budget);
    format!("{trimmed}\n{suffix}")
}

fn read_tail_bytes(path: &Path, max_bytes: usize) -> std::io::Result<String> {
    let length = fs::metadata(path)?.len();
    let start = length.saturating_sub(max_bytes as u64);
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut offset = 0;
    if start > 0 {
        while offset < bytes.len() && (bytes[offset] & 0b1100_0000) == 0b1000_0000 {
            offset += 1;
        }
    }
    Ok(String::from_utf8_lossy(&bytes[offset..]).into_owned())
}
