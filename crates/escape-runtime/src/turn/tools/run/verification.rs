use serde_json::{Map, Value};

use escape_types::VerifyStatus;

use crate::runtime::Runtime;
use crate::turn::verify::{self, VerificationObservation};

pub(in crate::turn) async fn record_tree_verification_for_tool(
    runtime: &Runtime,
    session_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) {
    if verify::is_managed_verification_metadata(metadata) {
        // Async recipe jobs are recorded by the pipeline watcher (once).
        return;
    }
    match tool_name {
        "shell" => record_shell(runtime, session_id, input, metadata).await,
        "job" | "lane" => record_job(runtime, session_id, tool_name, input, metadata).await,
        _ => {}
    }
}

async fn record_shell(
    runtime: &Runtime,
    session_id: &str,
    input: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) {
    if verify::shell_verification_pending(metadata) {
        return;
    }
    let Some(command) = input.get("command").and_then(Value::as_str) else {
        return;
    };
    let override_meta = verify::verification_override(metadata);
    if !verify::command_is_verification(command, metadata) {
        return;
    }
    let failure = verify::shell_failure_reason(metadata);
    let status = shell_status(metadata, failure.is_some());
    let exit = metadata
        .and_then(|m| m.get("exit").or_else(|| m.get("exitCode")))
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok());
    let duration = metadata
        .and_then(|m| m.get("durationMs").or_else(|| m.get("duration_ms")))
        .and_then(Value::as_u64);
    let job_id = metadata
        .and_then(|m| m.get("job").or_else(|| m.get("ticket")))
        .and_then(|value| match value {
            Value::String(id) => Some(id.clone()),
            Value::Object(object) => object.get("id").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        });
    let workdir = input
        .get("workdir")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let (scope, paths, recipe_id, repo_root, snapshot_hash) = override_parts(override_meta);
    let observation = VerificationObservation {
        command: command.to_owned(),
        workdir,
        repo_root,
        snapshot_hash,
        scope,
        paths,
        recipe_id,
        job_id,
        tool_call_id: None,
        source: "shell".to_owned(),
        status,
        exit_code: exit,
        duration_ms: duration,
        failure_signature: None,
    };
    runtime
        .record_session_verification_status(session_id, command, status, exit)
        .await;
    runtime
        .record_verification_observation(session_id, observation)
        .await;
}

fn shell_status(metadata: Option<&Map<String, Value>>, has_failure: bool) -> VerifyStatus {
    let status = metadata
        .and_then(|m| m.get("status"))
        .and_then(Value::as_str);
    if metadata
        .and_then(|m| m.get("timeout"))
        .and_then(Value::as_bool)
        == Some(true)
        || matches!(status, Some("timeout" | "timed_out"))
    {
        return VerifyStatus::Timeout;
    }
    if matches!(status, Some("cancelled" | "canceled")) {
        return VerifyStatus::Cancelled;
    }
    if has_failure || matches!(status, Some("failed" | "error")) {
        VerifyStatus::Failed
    } else if metadata.is_some_and(verify::metadata_map_is_degraded) {
        VerifyStatus::Degraded
    } else {
        VerifyStatus::Passed
    }
}

fn job_status(
    state_name: Option<&str>,
    job_obj: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) -> Option<VerifyStatus> {
    let degraded = verify::metadata_map_is_degraded(job_obj)
        || verify::metadata_is_degraded(job_obj.get("metadata"))
        || metadata.is_some_and(verify::metadata_map_is_degraded);
    match state_name {
        Some("degraded") => Some(VerifyStatus::Degraded),
        Some("succeeded") if degraded => Some(VerifyStatus::Degraded),
        Some("succeeded") => Some(VerifyStatus::Passed),
        Some("failed") => Some(VerifyStatus::Failed),
        Some("cancelled") => Some(VerifyStatus::Cancelled),
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
async fn record_job(
    runtime: &Runtime,
    session_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) {
    let Some(raw) = metadata.and_then(|m| m.get("job").or_else(|| m.get("ticket"))) else {
        return;
    };
    let job_value = match raw {
        Value::Object(_) => Some(raw.clone()),
        Value::String(id) => match runtime.jobs() {
            Some(service) => service
                .job(id)
                .await
                .and_then(|job| serde_json::to_value(job).ok()),
            None => None,
        },
        _ => None,
    };
    let Some(job) = job_value else {
        return;
    };
    let Some(job_obj) = job.as_object() else {
        return;
    };
    let state = job_obj.get("state");
    let state_name = state
        .and_then(|state| state.get("state"))
        .and_then(Value::as_str);
    let Some(status) = job_status(state_name, job_obj, metadata) else {
        return;
    };
    let command = job_obj
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.trim().is_empty())
        .or_else(|| input.get("command").and_then(Value::as_str))
        .or_else(|| job_obj.get("label").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    if command.trim().is_empty() {
        return;
    }
    let override_meta = verify::verification_override(metadata)
        .or_else(|| verify::verification_override(Some(job_obj)));
    if override_meta.is_none() && !verify::is_verification_command(&command) {
        return;
    }
    let exit = state
        .and_then(|state| state.get("exit"))
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
        .or_else(|| {
            metadata
                .and_then(|m| m.get("exit"))
                .and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        });
    let duration = job_obj
        .get("startedMs")
        .or_else(|| job_obj.get("started_ms"))
        .and_then(Value::as_i64)
        .zip(
            job_obj
                .get("finishedMs")
                .or_else(|| job_obj.get("finished_ms"))
                .and_then(Value::as_i64),
        )
        .and_then(|(started, finished)| u64::try_from(finished.saturating_sub(started)).ok())
        .or_else(|| {
            metadata
                .and_then(|m| m.get("durationMs").or_else(|| m.get("duration_ms")))
                .and_then(Value::as_u64)
        });
    let job_id = job_obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| match raw {
            Value::String(id) => Some(id.clone()),
            _ => None,
        });
    let workdir = job_obj
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| input.get("cwd").and_then(Value::as_str).map(str::to_owned));
    let (scope, paths, recipe_id, repo_root, snapshot_hash) = override_parts(override_meta);
    let observation = VerificationObservation {
        command: command.clone(),
        workdir,
        repo_root,
        snapshot_hash,
        scope,
        paths,
        recipe_id,
        job_id,
        tool_call_id: None,
        source: tool_name.to_owned(),
        status,
        exit_code: exit,
        duration_ms: duration,
        failure_signature: None,
    };
    if matches!(
        status,
        VerifyStatus::Passed | VerifyStatus::Failed | VerifyStatus::Degraded
    ) {
        runtime
            .record_session_verification_status(session_id, &command, status, exit)
            .await;
    }
    runtime
        .record_verification_observation(session_id, observation)
        .await;
}

#[allow(clippy::type_complexity)]
fn override_parts(
    override_meta: Option<verify::VerificationOverride>,
) -> (
    Option<escape_types::VerifyScope>,
    Option<Vec<String>>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    match override_meta {
        Some(meta) => (
            meta.scope,
            meta.paths,
            meta.recipe_id,
            meta.repo_root,
            meta.snapshot_hash,
        ),
        None => (None, None, None, None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shell_and_job_status_preserve_degraded_without_reporting_passed() {
        let degraded_shell = json!({ "status": "degraded", "exit": 0 });
        assert_eq!(
            shell_status(degraded_shell.as_object(), false),
            VerifyStatus::Degraded
        );
        let degraded_flag = json!({ "verification": { "degraded": true }, "exit": 0 });
        assert_eq!(
            shell_status(degraded_flag.as_object(), false),
            VerifyStatus::Degraded
        );
        assert_eq!(
            shell_status(degraded_shell.as_object(), true),
            VerifyStatus::Failed
        );

        let clean_job = json!({ "state": { "state": "succeeded" } });
        assert_eq!(
            job_status(Some("succeeded"), clean_job.as_object().expect("obj"), None),
            Some(VerifyStatus::Passed)
        );
        let degraded_job = json!({
            "state": { "state": "succeeded" },
            "metadata": { "verification": { "status": "degraded" } }
        });
        assert_eq!(
            job_status(
                Some("succeeded"),
                degraded_job.as_object().expect("obj"),
                None,
            ),
            Some(VerifyStatus::Degraded)
        );
        assert_eq!(
            job_status(Some("degraded"), clean_job.as_object().expect("obj"), None),
            Some(VerifyStatus::Degraded)
        );
    }
}
