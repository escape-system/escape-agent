
/// Cancels a child that exhausted its timeout so its actor settles and any
/// pending permission ask is dropped, then waits a bounded settle grace.
async fn interrupt_timed_out(runtime: &Runtime, child: &str, prompt_id: &str) {
    match runtime
        .interrupt_with_reason(child, escape_types::InterruptReason::Inactivity)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(child = %child, "timed-out subagent had no running execution to interrupt");
        }
        Err(error) => {
            tracing::warn!(child = %child, error = %error, "timed-out subagent could not be interrupted");
        }
    }
    let _ = wait_child(runtime, child, prompt_id, Some(TIMEOUT_SETTLE_GRACE), None).await;
}

pub(super) fn timeout_failure(
    child: &str,
    timeout: Duration,
    detail: &str,
) -> (String, String, Option<String>) {
    let (kind, elapsed, idle) = parse_timeout_detail(detail);
    let reason = if kind == "wall_cap" {
        format!("wall_cap after {}s", elapsed.unwrap_or(timeout.as_secs()))
    } else {
        format!("timeout after {}s", timeout.as_secs())
    };
    let timing = match (elapsed, idle) {
        (Some(elapsed), Some(idle)) => format!("; elapsed {elapsed}s, last progress {idle}s ago"),
        _ => String::new(),
    };
    let message = format!(
        "subagent {child} timed out after {}s ({kind}{timing}). Prior context and file reads remain intact in {child}; resume with subagent(sessionID=\"{child}\", prompt=\"...\") instead of spawning a new session.",
        timeout.as_secs()
    );
    ("failed".to_owned(), message, Some(reason))
}
