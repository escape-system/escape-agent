//! Collect per-step tool outcomes as evidence for the step-budget policy.

use escape_types::message::{AssistantPart, ToolState};
use serde_json::Value;

use super::evaluate::{Observation, ToolObservation};

/// Append the tool parts of one finished step to the turn-wide evidence log.
///
/// The step that reaches the limit is a `final_call`: it is streamed with tools
/// disabled and the streamer drops tool events in that mode, so its content
/// carries text only. Evidence therefore has to be collected as each tool-using
/// step completes, which also matches "what did the turn actually do".
pub(in crate::turn) fn observe(accumulated: &mut Vec<ToolObservation>, parts: &[AssistantPart]) {
    for part in parts {
        let AssistantPart::Tool(tool) = part else {
            continue;
        };
        let outcome = match &tool.state {
            ToolState::Completed {
                input, metadata, ..
            } => {
                if tool.name == "shell"
                    && let Some(reason) =
                        crate::turn::verify::shell_failure_reason(metadata.as_ref())
                {
                    let cmd = input
                        .get("command")
                        .and_then(Value::as_str)
                        .map(|raw| {
                            raw.split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(80)
                                .collect::<String>()
                        })
                        .filter(|s| !s.is_empty());
                    let detail = match cmd {
                        Some(cmd) => format!("{cmd}: {reason}"),
                        None => reason,
                    };
                    Observation::Err(detail)
                } else {
                    Observation::Ok
                }
            }
            ToolState::Error { error, .. } => Observation::Err(error.message.clone()),
            ToolState::Streaming { .. } | ToolState::Running { .. } => Observation::Other,
        };
        accumulated.push(ToolObservation {
            name: tool.name.clone(),
            outcome,
        });
    }
}
