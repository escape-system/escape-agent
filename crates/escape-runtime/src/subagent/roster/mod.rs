mod entries;
mod inbox;
mod scope;
mod wait;

pub(in crate::subagent) use scope::{
    coordinator_min_progress_age, has_busy_coordinated_child, has_busy_harness_child,
};

use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use entries::build_roster_body;
use wait::{parse_roster_args, resolve_roster_wait};

const MAX_ROSTER_WAIT_SECONDS: u64 = 900;

#[derive(Debug, Clone)]
pub(super) struct RosterTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for RosterTool {
    fn name(&self) -> &'static str {
        "roster"
    }

    fn description(&self) -> &'static str {
        "List the parent, siblings and children of this session. Returns ids, agents, statuses and titles only. Pass `wait_seconds` to wait until a running child settles or a message arrives (and `wait_all: true` to wait until all watched busy children finish in one call instead of looping)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "wait_seconds": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_ROSTER_WAIT_SECONDS,
                    "description": "Optional seconds to wait until running children settle or a peer/subagent message arrives in this session's inbox before returning."
                },
                "wait_all": {
                    "type": "boolean",
                    "description": "When true alongside `wait_seconds`, wait until ALL currently busy (or listed `session_ids`) children have settled instead of waking as soon as the first one finishes."
                },
                "session_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of child session ids to watch when waiting."
                },
                "include_completed": {
                    "type": "boolean",
                    "description": "When false, omit already-settled completed/archived entries (except newly settledIDs or explicitly listed session_ids) from children/siblings while keeping accurate counts. Defaults to true."
                }
            },
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let args = parse_roster_args(&input);
        let (wait_outcome, harness_serialized_notice) =
            resolve_roster_wait(runtime, &caller, &args, ctx.cancel.as_ref()).await?;
        let body = build_roster_body(
            runtime,
            &caller,
            &args,
            wait_outcome,
            harness_serialized_notice,
        )
        .await?;
        Ok(ToolResult::text(body.to_string()).with_metadata(body))
    }
}
