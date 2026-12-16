use serde_json::{Map, Value};

use crate::runtime::Runtime;

pub(in crate::turn) async fn record_tree_verification_for_tool(
    runtime: &Runtime,
    session_id: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) {
    match tool_name {
        "shell" => {
            if crate::turn::verify::shell_verification_pending(metadata) {
                return;
            }
            let Some(command) = input.get("command").and_then(Value::as_str) else {
                return;
            };
            if !crate::turn::verify::is_verification_command(command) {
                return;
            }
            let failure = crate::turn::verify::shell_failure_reason(metadata);
            let exit = metadata
                .and_then(|m| m.get("exit"))
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            runtime
                .record_session_verification(session_id, command, failure.is_none(), exit)
                .await;
        }
        "job" | "lane" => {
            let Some(job) = metadata.and_then(|m| m.get("job").or_else(|| m.get("ticket"))) else {
                return;
            };
            let Some(command) = job.get("command").and_then(Value::as_str) else {
                return;
            };
            if !crate::turn::verify::is_verification_command(command) {
                return;
            }
            let state = job
                .get("state")
                .and_then(|s| s.get("state"))
                .and_then(Value::as_str);
            let exit = job
                .get("state")
                .and_then(|s| s.get("exit"))
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            match state {
                Some("succeeded") => {
                    runtime
                        .record_session_verification(session_id, command, true, exit.or(Some(0)))
                        .await;
                }
                Some("failed") => {
                    runtime
                        .record_session_verification(session_id, command, false, exit.or(Some(1)))
                        .await;
                }
                _ => {}
            }
        }
        _ => {}
    }
}
