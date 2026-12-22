use escape_store::{GoalPatch, NewGoal, StoreError};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use escape_types::{GoalId, now_millis};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::util::{
    is_terminal, load_goal, optional_str, pretty, record_note, required_str, required_string_list,
    session_root, store_error, string_list,
};

pub(super) struct GoalSetTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for GoalSetTool {
    fn name(&self) -> &'static str {
        "goal_set"
    }

    fn description(&self) -> &'static str {
        "Start a goal for this session tree. Fails when the root already has an active goal."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "objective": {
                    "type": "string",
                    "description": "One-line outcome the session tree must achieve."
                },
                "criteria": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Acceptance criteria the observer uses to judge completion."
                }
            },
            "required": ["objective", "criteria"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let objective = required_str(&input, "objective")?;
        let criteria = required_string_list(&input, "criteria")?;
        let node = self
            .runtime
            .inner
            .config
            .store
            .session_node(&ctx.session_id)
            .await
            .map_err(|error| store_error(&error))?
            .ok_or_else(|| {
                ToolError::new(format!("session {} is not registered", ctx.session_id))
            })?;
        let goal = self
            .runtime
            .inner
            .config
            .store
            .set_goal(NewGoal {
                id: GoalId::new().into_inner(),
                root_id: node.root_id.clone(),
                objective,
                criteria,
                model: node.model.clone(),
                time_created: now_millis(),
            })
            .await
            .map_err(|error| match error {
                StoreError::Conflict(message) => ToolError::new(format!(
                    "cannot set goal: {message}. Update or complete the existing goal first."
                )),
                other => store_error(&other),
            })?;
        Ok(ToolResult::text(format!(
            "Goal created for root session {}.\n{}",
            node.root_id,
            pretty(&goal)
        )))
    }
}

pub(super) struct GoalUpdateTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for GoalUpdateTool {
    fn name(&self) -> &'static str {
        "goal_update"
    }

    fn description(&self) -> &'static str {
        "Report goal progress or block the goal. The observer still decides completion."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "progress": {
                    "type": "string",
                    "description": "What changed since the last report; refreshes last_progress."
                },
                "blocked_reason": {
                    "type": "string",
                    "description": "Why the goal cannot proceed; sets the goal status to blocked."
                }
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let progress = optional_str(&input, "progress");
        let blocked = optional_str(&input, "blocked_reason");
        if progress.is_none() && blocked.is_none() {
            return Err(ToolError::new(
                "goal_update needs `progress` or `blocked_reason`",
            ));
        }

        let root = session_root(&self.runtime, &ctx.session_id).await?;
        let goal = load_goal(&self.runtime, &root).await?;
        let status = goal
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active");
        if status == "done" && blocked.is_none() {
            return Ok(ToolResult::text(format!(
                "Goal is already done.\n{}",
                pretty(&goal)
            )));
        }
        if is_terminal(status) {
            return Err(ToolError::new(format!(
                "goal is already {status}; start a new goal with goal_set"
            )));
        }
        let id = goal
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("stored goal has no id"))?
            .to_owned();

        let patch = GoalPatch {
            last_progress: progress.as_ref().map(|_| now_millis()),
            status: blocked.as_ref().map(|_| "blocked".to_owned()),
            ..GoalPatch::default()
        };
        let mut notes = Vec::new();
        if let Some(progress) = &progress {
            notes.push(format!("Goal progress: {progress}"));
        }
        if let Some(reason) = &blocked {
            notes.push(format!("Goal blocked: {reason}"));
        }

        let updated = self
            .runtime
            .inner
            .config
            .store
            .update_goal(&id, patch)
            .await
            .map_err(|error| store_error(&error))?
            .ok_or_else(|| ToolError::new(format!("goal {id} disappeared")))?;

        if !notes.is_empty()
            && let Err(error) = record_note(&self.runtime, &ctx.session_id, &id, &notes).await
        {
            return Err(ToolError::new(format!(
                "goal was updated but the note could not be recorded: {error}"
            )));
        }

        Ok(ToolResult::text(pretty(&updated)))
    }
}

pub(super) struct GoalCompleteTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for GoalCompleteTool {
    fn name(&self) -> &'static str {
        "goal_complete"
    }

    fn description(&self) -> &'static str {
        "Record evidence that the goal is complete and ask the observer to judge. Never marks the goal done directly."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "evidence": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Message or tool-call ids that satisfy the criteria."
                }
            },
            "required": ["evidence"]
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let evidence = required_string_list(&input, "evidence")?;
        let root = session_root(&self.runtime, &ctx.session_id).await?;
        let goal = load_goal(&self.runtime, &root).await?;
        let status = goal
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active");
        if status == "done" {
            return Ok(ToolResult::text(format!(
                "Goal is already done.\n{}",
                pretty(&goal)
            )));
        }
        if is_terminal(status) {
            return Err(ToolError::new(format!("goal is already {status}")));
        }
        let id = goal
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("stored goal has no id"))?
            .to_owned();
        let (_, unverified) = self.runtime.collect_tree_goal_linkage(&root).await;
        if !unverified.is_empty() {
            return Err(ToolError::new(format!(
                "VerificationRequiredError: cannot complete goal `{id}` while unverified code changes, degraded checks, or failed checks remain: {}. Run passing tests/checks (or delegate via `foreman`/`job`) before calling `goal_complete`.",
                unverified.join(", ")
            )));
        }
        if self.runtime.observer_host().is_none() {
            return Err(ToolError::new(
                "observer is not configured; cannot run a goal check",
            ));
        }

        let mut merged = string_list(goal.get("evidence"));
        for item in evidence {
            if !merged.iter().any(|existing| existing == &item) {
                merged.push(item);
            }
        }

        let updated = self
            .runtime
            .inner
            .config
            .store
            .update_goal(
                &id,
                GoalPatch {
                    evidence: Some(merged),
                    ..GoalPatch::default()
                },
            )
            .await
            .map_err(|error| store_error(&error))?
            .ok_or_else(|| ToolError::new(format!("goal {id} disappeared")))?;

        let check_outcome = self
            .runtime
            .request_goal_check_detail(&root)
            .await
            .map_err(|error| {
                ToolError::new(format!(
                    "evidence was recorded but the observer check could not be requested: {error}"
                ))
            })?;

        let post_check = load_goal(&self.runtime, &root).await.unwrap_or(updated);
        let post_status = post_check
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active");
        let summary = if post_status == "done" {
            "Goal marked done.".to_owned()
        } else if let Some((applied, reason)) = check_outcome {
            let verb = if applied { "verdict" } else { "rejected" };
            format!("Evidence recorded; goal remains {post_status} (observer {verb}: {reason}).")
        } else {
            format!("Evidence recorded; goal remains {post_status}.")
        };

        Ok(ToolResult::text(format!(
            "{summary}\n{}",
            pretty(&post_check)
        )))
    }
}

pub(super) struct GoalStatusTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for GoalStatusTool {
    fn name(&self) -> &'static str {
        "goal_status"
    }

    fn description(&self) -> &'static str {
        "Return the goal for this session tree: status, rounds, stalls and evidence."
    }

    fn schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        let root = session_root(&self.runtime, &ctx.session_id).await?;
        let Some(mut goal) = self
            .runtime
            .inner
            .config
            .store
            .get_goal(&root)
            .await
            .map_err(|error| store_error(&error))?
        else {
            return Ok(ToolResult::text(format!(
                "No goal is set for root session {root}."
            )));
        };
        let (jobs, unverified) = self.runtime.collect_tree_goal_linkage(&root).await;
        if let Some(obj) = goal.as_object_mut() {
            if !jobs.is_empty() {
                obj.insert("linkedJobs".to_owned(), json!(jobs));
            }
            if !unverified.is_empty() {
                obj.insert("unverifiedMutations".to_owned(), json!(unverified));
            }
        }
        Ok(ToolResult::text(pretty(&goal)))
    }
}
