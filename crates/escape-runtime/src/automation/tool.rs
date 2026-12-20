//! Runtime tools (`automation_create`, `automation_list`, `automation_pause`,
//! `automation_resume`, `automation_delete`) and `/automation` command prompt.

use std::sync::Arc;

use async_trait::async_trait;
use escape_jobs::format_iso_in_tz;
use escape_tools::{Tool, ToolContext, ToolError, ToolRegistry, ToolResult, util};
use escape_types::{
    AutomationActionInput, AutomationCreateInput, AutomationId, AutomationInfo, AutomationTarget,
    AutomationTrigger, ProjectId, SessionId, SessionInfo, SessionTarget, SubagentTarget,
};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::AutomationService;

/// System/command prompt used by `/automation` slash command handlers.
pub const AUTOMATION_COMMAND_PROMPT: &str = "Manage scheduled automations for this project using \
`automation_create`, `automation_list`, `automation_pause`, `automation_resume`, and \
`automation_delete`. Use `at` (ISO time, wall-clock in `tz`, or \"in <duration>\"), `every` \
(duration >= 60s), or `cron` (5-field cron or 6-field with a single fixed second), with either \
`prompt` (defaults to the current session unless `session_id` or `subagent` is specified) or \
`command` (runs on the job conveyor). Confirm the created/updated automation ID, schedule, and \
next run timestamp in the automation's timezone.";

/// Factory for the five automation management tools.
#[derive(Clone, Debug)]
pub struct AutomationTools {
    runtime: Runtime,
}

impl AutomationTools {
    #[must_use]
    pub fn new(runtime: Runtime) -> Self {
        Self { runtime }
    }

    /// Registry containing `automation_create`, `automation_list`,
    /// `automation_pause`, `automation_resume`, and `automation_delete`.
    #[must_use]
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(AutomationCreateTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(AutomationListTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(AutomationPauseTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(AutomationResumeTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(AutomationDeleteTool {
            runtime: self.runtime.clone(),
        }));
        registry
    }
}

async fn require_service_and_project(
    runtime: &Runtime,
    ctx: &ToolContext,
) -> Result<(Arc<AutomationService>, ProjectId, Option<String>), ToolError> {
    let service = runtime
        .automations()
        .ok_or_else(|| ToolError::new("Automations service is not configured"))?;
    let directory = ctx.directory.to_string_lossy();
    if !service.enabled(&directory) {
        return Err(ToolError::new("Automations are disabled in config"));
    }
    let session_value = runtime
        .inner
        .config
        .store
        .get_session(&ctx.session_id)
        .await
        .map_err(|error| ToolError::new(error.to_string()))?
        .ok_or_else(|| ToolError::new(format!("session not found: {}", ctx.session_id)))?;
    let session: SessionInfo = serde_json::from_value(session_value)
        .map_err(|error| ToolError::new(format!("invalid session record: {error}")))?;
    Ok((service, session.project_id, session.agent))
}

fn format_trigger(trigger: &AutomationTrigger) -> String {
    match trigger {
        AutomationTrigger::At { at, .. } => format!("at {at}"),
        AutomationTrigger::Every { every, .. } => format!("every {every}"),
        AutomationTrigger::Cron { cron, .. } => format!("cron `{cron}`"),
        AutomationTrigger::Event { server, event, .. } => format!("event {server}:{event}"),
    }
}

fn format_summary_line(info: &AutomationInfo) -> String {
    let state = if info.running == Some(true) {
        format!("{}, running", info.status.as_str())
    } else {
        info.status.as_str().to_owned()
    };
    let next = info
        .next_due_at
        .map_or_else(|| "-".to_owned(), |ts| format_iso_in_tz(ts, &info.tz));
    let last = info
        .last_outcome
        .map_or("-", escape_types::AutomationOutcome::as_str);
    format!(
        "{} [{}] \"{}\" ({}, tz={}) next={} runs={} last={}",
        info.id.as_str(),
        state,
        info.name,
        format_trigger(&info.trigger),
        info.tz,
        next,
        info.run_count,
        last,
    )
}

struct AutomationCreateTool {
    runtime: Runtime,
}

#[async_trait]
impl Tool for AutomationCreateTool {
    fn name(&self) -> &'static str {
        "automation_create"
    }

    fn description(&self) -> &'static str {
        "Create a durable scheduled automation (`at`, `every`, or `cron`) that delivers a prompt or runs a shell command via the job conveyor."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Human-readable name for the automation." },
                "at": { "type": "string", "description": "One-shot instant: RFC3339, wall-clock in `tz`, epoch ms, or \"in <duration>\"." },
                "every": { "type": "string", "description": "Repeat interval (at least 60 seconds), e.g. \"5 minutes\" or \"2 hours\"." },
                "cron": { "type": "string", "description": "5-field cron expression (or 6-field with a single fixed second)." },
                "tz": { "type": "string", "description": "IANA timezone (e.g. \"Europe/Istanbul\") or \"UTC\" / fixed offset." },
                "expires": { "type": "string", "description": "Optional expiry timestamp in the same format as `at`." },
                "prompt": { "type": "string", "description": "Prompt text to deliver (mutually exclusive with `command`)." },
                "command": { "type": "string", "description": "Shell command to run on the job conveyor (mutually exclusive with `prompt`)." },
                "session_id": { "type": "string", "description": "Target session ID for `prompt` (defaults to the current session)." },
                "subagent": { "type": "string", "description": "Spawn a silent child session running this subagent on every firing." },
                "model": { "type": "string", "description": "Optional `provider/model` override when using `subagent`." }
            },
            "required": ["name"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let (service, _project_id, caller_agent) =
            require_service_and_project(&self.runtime, ctx).await?;
        let name = util::required_string(&input, "name")?;
        let tz = util::optional_string(&input, "tz")?;
        let expires = util::optional_string(&input, "expires")?;

        let at = util::optional_string(&input, "at")?;
        let every = util::optional_string(&input, "every")?;
        let cron = util::optional_string(&input, "cron")?;
        let trigger = match (at, every, cron) {
            (Some(at), None, None) => AutomationTrigger::At { at, tz },
            (None, Some(every), None) => AutomationTrigger::Every { every, tz },
            (None, None, Some(cron)) => AutomationTrigger::Cron { cron, tz },
            _ => {
                return Err(ToolError::new(
                    "Invalid arguments: provide exactly one of `at`, `every`, or `cron`",
                ));
            }
        };

        let prompt = util::optional_string(&input, "prompt")?;
        let command = util::optional_string(&input, "command")?;
        let target_session = util::optional_string(&input, "session_id")?;
        let subagent = util::optional_string(&input, "subagent")?;
        let model = util::optional_string(&input, "model")?;

        let action = match (prompt, command) {
            (Some(prompt), None) => {
                let to = match (target_session, subagent) {
                    (Some(_), Some(_)) => {
                        return Err(ToolError::new(
                            "Invalid arguments: provide either `session_id` or `subagent`, not both",
                        ));
                    }
                    (Some(sid), None) => Some(AutomationTarget::Session(SessionTarget {
                        session: SessionId::from_wire(sid),
                    })),
                    (None, Some(subagent)) => Some(AutomationTarget::Subagent(SubagentTarget {
                        subagent,
                        model,
                    })),
                    (None, None) => None,
                };
                AutomationActionInput::Prompt { prompt, to }
            }
            (None, Some(command)) => AutomationActionInput::Shell { command },
            _ => {
                return Err(ToolError::new(
                    "Invalid arguments: provide exactly one of `prompt` or `command`",
                ));
            }
        };

        let info = service
            .create(
                AutomationCreateInput {
                    session_id: Some(SessionId::from_wire(ctx.session_id.clone())),
                    directory: Some(ctx.directory.to_string_lossy().into_owned()),
                    name,
                    trigger,
                    action,
                    expires,
                },
                caller_agent.as_deref(),
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let meta = serde_json::to_value(&info).ok();
        Ok(ToolResult::new(
            Some(format!("Created {}", format_summary_line(&info))),
            None,
            meta,
        ))
    }
}

struct AutomationListTool {
    runtime: Runtime,
}

#[async_trait]
impl Tool for AutomationListTool {
    fn name(&self) -> &'static str {
        "automation_list"
    }

    fn description(&self) -> &'static str {
        "List durable automations belonging to the current project."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        let (service, project_id, _) = require_service_and_project(&self.runtime, ctx).await?;
        let items = service
            .list(Some(&project_id), None, None)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        if items.is_empty() {
            return Ok(ToolResult::text("No automations in this project."));
        }
        let body = items
            .iter()
            .map(format_summary_line)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ToolResult::new(
            Some(body),
            None,
            Some(json!({ "items": items })),
        ))
    }
}

struct AutomationPauseTool {
    runtime: Runtime,
}

#[async_trait]
impl Tool for AutomationPauseTool {
    fn name(&self) -> &'static str {
        "automation_pause"
    }

    fn description(&self) -> &'static str {
        "Pause an active automation in the current project."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Automation ID (`aut_...`)." }
            },
            "required": ["id"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let (service, project_id, _) = require_service_and_project(&self.runtime, ctx).await?;
        let id = AutomationId::from_wire(util::required_string(&input, "id")?);
        let _ = service
            .get(&id, Some(&project_id))
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let info = service
            .pause(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let meta = serde_json::to_value(&info).ok();
        Ok(ToolResult::new(
            Some(format!("Paused {}", format_summary_line(&info))),
            None,
            meta,
        ))
    }
}

struct AutomationResumeTool {
    runtime: Runtime,
}

#[async_trait]
impl Tool for AutomationResumeTool {
    fn name(&self) -> &'static str {
        "automation_resume"
    }

    fn description(&self) -> &'static str {
        "Resume a paused automation in the current project."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Automation ID (`aut_...`)." }
            },
            "required": ["id"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let (service, project_id, _) = require_service_and_project(&self.runtime, ctx).await?;
        let id = AutomationId::from_wire(util::required_string(&input, "id")?);
        let _ = service
            .get(&id, Some(&project_id))
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let info = service
            .resume(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let meta = serde_json::to_value(&info).ok();
        Ok(ToolResult::new(
            Some(format!("Resumed {}", format_summary_line(&info))),
            None,
            meta,
        ))
    }
}

struct AutomationDeleteTool {
    runtime: Runtime,
}

#[async_trait]
impl Tool for AutomationDeleteTool {
    fn name(&self) -> &'static str {
        "automation_delete"
    }

    fn description(&self) -> &'static str {
        "Delete an automation and its run history in the current project."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Automation ID (`aut_...`)." }
            },
            "required": ["id"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let (service, project_id, _) = require_service_and_project(&self.runtime, ctx).await?;
        let id = AutomationId::from_wire(util::required_string(&input, "id")?);
        let _ = service
            .get(&id, Some(&project_id))
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        service
            .remove(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ToolResult::new(
            Some(format!("Deleted automation {}", id.as_str())),
            None,
            Some(json!({ "id": id.as_str(), "deleted": true })),
        ))
    }
}
