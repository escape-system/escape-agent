use serde_json::{Map, Value};

/// Returns `true` when completed shell/job metadata indicates execution is still queued or pending
/// rather than having finished and passed.
#[must_use]
pub(in crate::turn) fn shell_verification_pending(metadata: Option<&Map<String, Value>>) -> bool {
    let Some(obj) = metadata else {
        return false;
    };
    if obj.get("queued").and_then(Value::as_bool) == Some(true)
        || obj.get("pending").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    obj.get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| {
            matches!(
                status,
                "queued" | "held" | "scheduled" | "waiting_dep" | "running" | "pending_restart"
            )
        })
}

/// Returns a failure reason when completed `shell` metadata reports a timeout,
/// terminating signal, non-zero exit code, or failed status.
#[must_use]
pub(in crate::turn) fn shell_failure_reason(
    metadata: Option<&Map<String, Value>>,
) -> Option<String> {
    let obj = metadata?;
    if obj.get("timeout").and_then(Value::as_bool) == Some(true) {
        return Some("shell command timed out".to_owned());
    }
    if let Some(signal) = obj.get("signal").and_then(Value::as_str) {
        return Some(format!("shell command killed by {signal}"));
    }
    if let Some(exit) = obj
        .get("exit")
        .or_else(|| obj.get("exitCode"))
        .and_then(Value::as_i64)
        && exit != 0
    {
        return Some(format!("shell command exited with code {exit}"));
    }
    if let Some(status) = obj.get("status").and_then(Value::as_str)
        && matches!(
            status,
            "failed" | "error" | "timeout" | "timed_out" | "cancelled"
        )
    {
        return Some(format!("shell command status: {status}"));
    }
    None
}
