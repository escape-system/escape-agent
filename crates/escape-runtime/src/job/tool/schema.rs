//! Tool schema for the `job` tool.

use serde_json::{Value, json};

fn insert_schedule_props(props: &mut serde_json::Map<String, Value>) {
    props.insert("depends_on".to_owned(), json!({ "type": "array", "items": { "type": "string" }, "description": "Upstream job ids that must succeed before this job runs." }));
    props.insert("delay_ms".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "One-shot delay in milliseconds before firing (`schedule` or `restart`)." }));
    props.insert("at_ms".to_owned(), json!({ "type": "integer", "description": "Absolute epoch ms trigger timestamp for `schedule`." }));
    props.insert("every_ms".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "Repeating interval in milliseconds for `schedule` (0 or omitted disables)." }));
    props.insert("cron".to_owned(), json!({ "type": "string", "description": "Five-field cron expression (`min hour dom month dow`) for `schedule`." }));
    props.insert("tz".to_owned(), json!({ "type": "string", "description": "Timezone for cron (`UTC` or `+HH:MM` / `-HH:MM`)." }));
    props.insert("max_runs".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "Maximum executions for repeating `schedule` jobs (0 or omitted means unlimited)." }));
    props.insert("timeout_ms".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "Wait budget in ms for `wait` (default 300000; 0 waits until terminal)." }));
    props.insert("include_terminal".to_owned(), json!({ "type": "boolean", "description": "Include recently completed/failed/merged/cancelled jobs in `status`/`list`." }));
    props.insert("session_id".to_owned(), json!({ "type": "string", "description": "Target session id for `notify` or `restart` resume." }));
    props.insert(
        "text".to_owned(),
        json!({ "type": "string", "description": "Notification message text for `notify`." }),
    );
    props.insert("tree_rev".to_owned(), json!({ "type": "string", "description": "Optional git tree revision key for cargo coalescing." }));
}

pub(super) fn job_schema() -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": [
                    "queue", "schedule", "status", "list", "wait", "order",
                    "hold", "release", "merge", "split", "cancel", "restart", "notify", "deploy"
                ],
                "description": "Conveyor operation to perform (`list` aliases `status`)."
            },
            "job_id": { "type": "string", "description": "Target job id for `status`, `wait`, `order`, `hold`, `release`, `split`, or `cancel`." },
            "ticket": { "type": "string", "description": "Compat alias for `job_id`." },
            "job_ids": { "type": "array", "items": { "type": "string" }, "description": "List of job ids to combine for `merge`." },
            "commands": { "type": "array", "items": { "type": "string" }, "description": "Replacement command steps for `split`." },
            "sequential": { "type": "boolean", "description": "For `split`: chain child jobs via `depends_on` sequentially when true." },
            "separator": { "type": "string", "description": "For `merge`: join separator when `command` is omitted (defaults to ` && `)." },
            "lane": { "type": "string", "description": "Lane name override (`cargo:...`, `node:...`, `default`, `prompt`, `restart`), or filter for `status`." },
            "command": { "type": "string", "description": "Shell command for `queue`/`schedule` or explicit compound command for `merge`." },
            "prompt": { "type": "string", "description": "Scheduled wakeup prompt text for `schedule` timer/cron jobs." },
            "resume_prompt": { "type": "string", "description": "Prompt delivered to the caller session after boot for `restart`." },
            "reason": { "type": "string", "description": "Human-readable reason for `restart`, `split`, or `queue`." },
            "label": { "type": "string", "description": "Short display label on the conveyor." },
            "cwd": { "type": "string", "description": "Working directory for command jobs (defaults to workspace cwd)." },
            "priority": { "type": "integer", "description": "Dispatch priority (higher runs first)." },
            "owner": { "type": "string", "description": "Owning session id (defaults to caller session)." },
            "notify": { "type": "boolean", "description": "Automatically notify the owning/requester session when the job finishes (defaults to true for `queue`/`schedule`)." },
            "hold": { "type": "boolean", "description": "Place a newly created `queue` or `merge` job in `held` state until `release`." },
            "serviceID": { "type": "string", "description": "Workspace manifest service id for `deploy`." },
            "repoID": { "type": "string", "description": "Repository id for `deploy` (must match the service repository)." },
            "recipeID": { "type": "string", "description": "Staging/build verification recipe id for `deploy`." },
            "artifactPath": { "type": "string", "description": "Artifact path relative to the repository root for `deploy`." },
            "targetPath": { "type": "string", "description": "Live target path override inside service livePath/livePaths for `deploy`." },
            "version": { "type": "string", "description": "Deploy version `[A-Za-z0-9._+-]{1,128}`." },
            "dryRun": { "type": "boolean", "description": "Stage and verify without swapping the live target (`deploy`)." },
            "sessionID": { "type": "string", "description": "Owning/notified session id for `deploy` (defaults to caller session)." }
        },
        "required": ["action"],
        "additionalProperties": false
    });
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        insert_schedule_props(props);
    }
    schema
}
