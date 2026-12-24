use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use escape_types::WaitStatus;
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::super::settings::available_agents;
use super::super::tree::{load_info, optional_bool, optional_str, required_str};
use super::super::wait::{
    finish_foreground, register_subagent_wait, spawn_coordinator_watcher_tracked,
    spawn_watcher_tracked,
};
use super::continue_child::continue_child;
use super::partition::execute_partitioned;
use super::prepare::{
    create_and_notify_child, parse_optional_usize, prepare_spawn_context, reserve_spawn_slots,
    resolve_manual_partition,
};
use super::{PartitionPlan, normalize_partition_args};

#[derive(Debug, Clone)]
pub(in crate::subagent) struct SubagentTool {
    pub(in crate::subagent) runtime: Runtime,
    /// `subagents.background_default` captured when the tool was built, so the
    /// schema states the default the execution path will actually use.
    pub(in crate::subagent) background_default: bool,
    /// Whether `heavy` subagent spawning is enabled in active session flags.
    pub(in crate::subagent) heavy_enabled: Arc<AtomicBool>,
    /// Whether `foreman` conveyor coordinator spawning is enabled in active session flags.
    pub(in crate::subagent) foreman_enabled: Arc<AtomicBool>,
}

impl SubagentTool {
    /// Schema text for `background`, naming the configured default and its
    /// consequence.
    fn background_description(&self) -> String {
        if self.background_default {
            "Defaults to true (subagents.background_default): returns immediately with \
             {\"status\":\"running\"} and the child's final text arrives later as a synthetic \
             parent message. Pass false to wait for the result in this call."
                .to_owned()
        } else {
            "Defaults to false (subagents.background_default): waits for the child's final text \
             in this call. Pass true to return immediately and receive the result later as a \
             synthetic parent message."
                .to_owned()
        }
    }

    /// Schema text naming the agents the model may spawn. Read per request so
    /// agents added to the configuration appear on the next turn.
    fn agent_description(&self) -> String {
        let config = &self.runtime.inner.config.config;
        let merged = config.merged();
        let default_agent = merged
            .pointer("/subagents/default_agent")
            .and_then(Value::as_str)
            .unwrap_or("general");
        let mut available = available_agents(config);
        if !self.heavy_enabled.load(Ordering::Relaxed) {
            available.retain(|id| id != "heavy");
        }
        if !self.foreman_enabled.load(Ordering::Relaxed) {
            available.retain(|id| id != "foreman");
        }
        if available.is_empty() {
            format!(
                "Subagent id to spawn. Omit it to use the configured default `{default_agent}`."
            )
        } else {
            format!(
                "Subagent id to spawn, one of: {}. Omit it to use the configured default \
                 `{default_agent}`.",
                available.join(", ")
            )
        }
    }
}

#[async_trait::async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &'static str {
        "subagent"
    }

    fn description(&self) -> &'static str {
        "Continue an existing subagent (`sessionID`) or create a new child session. ALWAYS pass `sessionID` to resume a failed, timed-out, cooled-down, or incomplete child so its cached reads and context are preserved — NEVER spawn a duplicate `(retry)` session or a new agent just to re-forward a completed child's report (use `digest` or `sessionID` instead). Depending on `background` (default from configuration) it waits for the final text or returns immediately and delivers the result as a synthetic message. Omit `agent` to use the configured default."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string", "description": self.agent_description() },
                "description": { "type": "string", "description": "Short label shown in the session tree. Optional when continuing an existing `sessionID` (reuses its title); required for clarity when spawning a brand-new session." },
                "prompt": { "type": "string", "description": "Task text delivered to the child." },
                "model": { "type": "string", "description": "Optional model override: provider/id or provider/id#variant. Omit to inherit the agent or parent model." },
                "key": { "type": "string", "description": "Optional credential id, exact/normalized label, 'env', or 'auto' for balanced healthy-key rotation. Omit to automatically load-balance across multiple healthy keys or keep a healthy pinned parent key." },
                "sessionID": { "type": "string", "description": "Continue an existing direct child, descendant, or peer coordinator (`organizer`). REQUIRED when retrying/resuming a failed, timed-out, or interrupted child or asking an existing child to resend/finish its report — preserves all prior context and file reads. Omit only when starting a genuinely new task." },
                "force_new": { "type": "boolean", "description": "Bypass duplicate/(retry) protection when you intentionally want a brand-new blank-slate session despite a matching failed or interrupted child." },
                "background": { "type": "boolean", "description": self.background_description() },
                "role": { "type": "string", "enum": ["worker", "coordinator"], "description": "Child policy role." },
                "spawn": {
                    "type": "object",
                    "properties": {
                        "allow": { "type": "boolean", "description": "Allow the child to spawn its own children." },
                        "max_depth": { "type": "integer", "minimum": 0, "description": "Absolute tree depth cap for this subtree (must be >= this child's depth, i.e. parent.depth + 1). Omit to use the configured default." },
                        "attach": { "type": "string", "enum": ["peer", "parent", "child"], "description": "Optional placement: 'peer' places a coordinator at the caller's depth/parent with metadata.peerID pointing to the caller; 'parent' attaches a coordinator's worker directly onto its logical parent/peer session (routing completions/talk back to the coordinator); 'child' nests beneath the caller. Non-coordinator callers default coordinators to 'peer'; coordinators default worker spawns to 'parent'." }
                    },
                    "additionalProperties": false
                },
                "lane": { "type": "string", "description": "Lane hint recorded for the lane service." },
                "group": { "type": "string", "description": "Optional group label recorded in session metadata (docs/21-grouping.md)." },
                "partitions": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 16,
                    "description": "Batch mode (2..=16; 0 or omitted disables partitioning): automatically partition the task via `code_intel` graph clustering into N disjoint slices and launch N parallel workers in one call. Do not pass `partition_index` unless launching a single slice instead."
                },
                "partition_index": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 15,
                    "description": "Single-worker manual slice: 0-based slice index (pair with `partition_count` >= 2; omit `partitions` for clarity)."
                },
                "partition_count": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 16,
                    "description": "Single-worker manual slice (2..=16; 0 or omitted disables): total slice count paired with `partition_index` (omit when using `partitions`)."
                },
                "allow_peers": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Organizer/coordinator/root only: explicit sibling-messaging grants for the child (`ses_...`, `agent:<id>`, `group:<name>`, or `*`); stored in child metadata `subagent.allowPeers`."
                },
                "capabilities": {
                    "type": "array",
                    "items": {
                        "oneOf": [
                            { "type": "string", "description": "Dotted capability action such as fs.write, process.exec, verify or network." },
                            {
                                "type": "object",
                                "properties": {
                                    "action": { "type": "string" },
                                    "paths": { "type": "array", "items": { "type": "string" } },
                                    "commands": { "type": "array", "items": { "type": "string" } }
                                },
                                "required": ["action"],
                                "additionalProperties": false
                            }
                        ]
                    },
                    "description": "Optional mission capability grants delegated to this child (intersected with the mission profile; only actions the caller holds are allowed and recorded as mission.capability.delegated)."
                }
            },
            "required": ["prompt"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let warm = runtime.load_warm_caller(&caller).await?;
        let settings = warm.settings.clone();
        let raw_agent =
            optional_str(&input, "agent").unwrap_or_else(|| settings.limits.default_agent.clone());
        let agent = escape_config::normalize_agent_id(&raw_agent).to_owned();
        let target = optional_str(&input, "sessionID")
            .or_else(|| optional_str(&input, "session_id"))
            .filter(|s| {
                !matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "" | "none" | "null" | "undefined" | "new"
                )
            });
        let prompt = required_str(&input, "prompt")?;
        let description = match optional_str(&input, "description") {
            Some(desc) => desc,
            None => resolve_fallback_description(runtime, &agent, &prompt, target.as_deref()).await,
        };
        let background = optional_bool(&input, "background").unwrap_or(settings.background_default);
        let partitions = parse_optional_usize(&input, "partitions")?;
        let partition_index = parse_optional_usize(&input, "partition_index")?;
        let partition_count = parse_optional_usize(&input, "partition_count")?;

        if let Some(target) = target {
            let has_active_partition = partitions.is_some_and(|n| n > 1)
                || partition_count.is_some_and(|n| n > 1)
                || partition_index.is_some_and(|idx| idx > 0);
            if has_active_partition {
                return Err(ToolError::new(
                    "partition parameters cannot be combined with sessionID",
                ));
            }
            return continue_child(
                runtime,
                &caller,
                &target,
                &prompt,
                &description,
                background,
                &input,
                &warm,
                ctx.cancel.as_ref(),
            )
            .await;
        }

        let plan = normalize_partition_args(partitions, partition_index, partition_count)?;
        if super::super::rules::is_foreman_agent(&agent) && !warm.flags.effective_foreman_enabled()
        {
            let directory = ctx.directory.to_string_lossy().into_owned();
            return Err(super::super::rules::foreman_disabled(runtime, &caller, &directory).await);
        }
        let (partitions, manual_slice) = match plan {
            PartitionPlan::None => (None, None),
            PartitionPlan::Auto(count) => (Some(count), None),
            PartitionPlan::Manual { index, count } => (
                None,
                resolve_manual_partition(ctx, &prompt, Some(index), Some(count)).await?,
            ),
        };

        let ctx_spawn = prepare_spawn_context(runtime, &caller, &agent, &input, &warm).await?;
        let force_new = optional_bool(&input, "force_new").unwrap_or(false);
        if !force_new && partitions.is_none() && manual_slice.is_none() {
            check_duplicate_retry_spawn(runtime, ctx_spawn.reports_to(), &description).await?;
        }

        let caller_in_harness = runtime.is_harness_session_active(&caller);
        let child_in_harness = ctx_spawn
            .created_model
            .as_ref()
            .is_some_and(|model| runtime.model_uses_harness(model));
        if !background && caller_in_harness && child_in_harness {
            return Err(ToolError::new(format!(
                "Cannot run `subagent(agent=\"{}\", background=false)` synchronously inside an active serialized external-harness turn because parent and child share the harness session lock. Call `subagent` with `background: true` (or omit `background`) and finish this step so the child runs and wakes you automatically.",
                ctx_spawn.agent
            )));
        }

        if let Some(count) = partitions {
            return execute_partitioned(ctx, &ctx_spawn, &description, &prompt, count, background)
                .await;
        }

        reserve_spawn_slots(
            runtime,
            ctx_spawn.budget_owner(),
            &ctx_spawn.limits,
            ctx_spawn.active_children,
            1,
            ctx.cancel.as_ref(),
        )
        .await?;

        let (effective_prompt, partition_meta) = match manual_slice {
            Some((section, meta)) => (format!("{prompt}\n\n{section}"), Some(meta)),
            None => (prompt, None),
        };
        let child = create_and_notify_child(
            &ctx_spawn,
            &description,
            &effective_prompt,
            partition_meta.as_ref(),
        )
        .await?;
        let report_target = ctx_spawn.reports_to().to_owned();

        let child_timeout =
            super::super::wait::effective_child_timeout(settings.timeout, ctx_spawn.role);

        if background {
            let wait = register_subagent_wait(
                runtime,
                &caller,
                &child.session_id,
                false,
                WaitStatus::Detached,
            )
            .await?;
            let wait_id = wait.id().as_str().to_owned();
            if ctx_spawn.role == escape_subagents::Role::Coordinator {
                spawn_coordinator_watcher_tracked(
                    runtime.clone(),
                    report_target,
                    child.session_id.clone(),
                    agent,
                    description,
                    child.prompt_id,
                    child_timeout,
                    wait,
                );
            } else {
                spawn_watcher_tracked(
                    runtime.clone(),
                    report_target,
                    child.session_id.clone(),
                    agent,
                    description,
                    child.prompt_id,
                    child_timeout,
                    wait,
                );
            }
            let mut payload = ctx_spawn.result_metadata(&child.session_id, "running");
            if let Some(map) = payload.as_object_mut() {
                map.insert("waitID".to_owned(), Value::String(wait_id));
            }
            return Ok(ToolResult::text(payload.to_string()).with_metadata(payload));
        }
        let wait = register_subagent_wait(
            runtime,
            &caller,
            &child.session_id,
            true,
            WaitStatus::Foreground,
        )
        .await?;
        let mut running_meta = serde_json::Map::new();
        running_meta.insert(
            "waitID".to_owned(),
            Value::String(wait.id().as_str().to_owned()),
        );
        running_meta.insert(
            "sessionID".to_owned(),
            Value::String(child.session_id.clone()),
        );
        running_meta.insert("status".to_owned(), Value::String("running".to_owned()));
        crate::turn::report_tool_progress(running_meta);
        let mut foreground_settings = settings;
        foreground_settings.timeout = child_timeout;
        let mut result = finish_foreground(
            runtime,
            &report_target,
            &child.session_id,
            &agent,
            &description,
            &child.prompt_id,
            &foreground_settings,
            ctx.cancel.as_ref(),
            wait,
        )
        .await?;
        // The model-visible `<subagent …>` envelope is unchanged; the resolved
        // model, its provenance and the quota snapshot are metadata only, so
        // prompt caching and the documented parent view survive.
        ctx_spawn.annotate_metadata(&mut result);
        Ok(result)
    }
}

pub(in crate::subagent) fn guard_sync_harness_deadlock(
    background: bool,
    caller_in_harness: bool,
    child_in_harness: bool,
    agent: &str,
) -> Result<(), ToolError> {
    if !background && caller_in_harness && child_in_harness {
        return Err(ToolError::new(format!(
            "Cannot run `subagent(agent=\"{agent}\", background=false)` synchronously inside an active serialized external-harness turn because parent and child share the harness session lock. Call `subagent` with `background: true` (or omit `background`) and finish this step so the child runs and wakes you automatically."
        )));
    }
    Ok(())
}

async fn resolve_fallback_description(
    runtime: &Runtime,
    agent: &str,
    prompt: &str,
    target: Option<&str>,
) -> String {
    if let Some(target_id) = target
        && let Ok(info) = load_info(runtime, target_id).await
        && let Some(title) = info.title.filter(|t| !t.trim().is_empty())
    {
        return title;
    }
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let summary: String = first_line.chars().take(48).collect();
    if summary.is_empty() {
        format!("Run {agent}")
    } else if first_line.chars().count() > 48 {
        format!("{agent}: {summary}...")
    } else {
        format!("{agent}: {summary}")
    }
}

async fn check_duplicate_retry_spawn(
    runtime: &Runtime,
    owner: &str,
    description: &str,
) -> Result<(), ToolError> {
    let store = &runtime.inner.config.store;
    let mut children = store.children(owner).await.unwrap_or_default();
    if let Ok(peers) = store.peers(owner).await {
        for peer in peers {
            if !children.iter().any(|c| c.id == peer.id) {
                children.push(peer);
            }
        }
    }
    if let Ok(Some(owner_node)) = store.session_node(owner).await
        && let Ok(rows) = store.session_tree(&owner_node.root_id, 512).await
    {
        for row in rows {
            if row.id == owner || children.iter().any(|c| c.id == row.id) {
                continue;
            }
            let coordinated = if row.coordinator_id.as_deref() == Some(owner) {
                true
            } else {
                row.coordinator_id.is_none()
                    && store
                        .get_session(&row.id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|s| {
                            s.pointer("/metadata/coordinatorID")
                                .and_then(Value::as_str)
                                .map(|coord| coord == owner)
                        })
                        == Some(true)
            };
            if coordinated {
                children.push(row);
            }
        }
    }
    if children.is_empty() {
        return Ok(());
    }
    let (base_desc, is_retry_label) = normalize_retry_title(description);
    if base_desc.is_empty() {
        return Ok(());
    }
    for child in children.into_iter().rev() {
        if matches!(child.status.as_str(), "archived" | "busy") {
            continue;
        }
        let Ok(Some(session)) = store.get_session(&child.id).await else {
            continue;
        };
        let Some(title) = session
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let (child_base, _) = normalize_retry_title(title);
        if child_base.is_empty() {
            continue;
        }
        let is_failed_or_interrupted = matches!(child.status.as_str(), "failed" | "interrupted");
        let exact_match = child_base == base_desc;
        let retry_match =
            is_retry_label && (exact_match || titles_overlap(&child_base, &base_desc));
        if (is_failed_or_interrupted && exact_match) || retry_match {
            let status = child.status;
            return Err(ToolError::new(format!(
                "DuplicateSpawnError: found existing {status} subagent `{}` (\"{title}\") matching \"{description}\". Resume it with `subagent(sessionID=\"{}\", prompt=\"...\", background=true)` to preserve prior context and file reads, or inspect its report via `digest(session_id=\"{}\")`. Pass `force_new: true` only if you intentionally need a blank-slate session.",
                child.id, child.id, child.id
            ))
            .with_metadata(json!({
                "reason": "duplicate_subagent_spawn",
                "resumableSessionID": child.id,
                "status": status,
            })));
        }
    }
    Ok(())
}

fn normalize_retry_title(raw: &str) -> (String, bool) {
    let mut text = raw.trim().to_ascii_lowercase();
    let mut retry_marker = false;
    for suffix in [
        "(retry)",
        "[retry]",
        "- retry",
        ": retry",
        " retry",
        "(resume)",
        "[resume]",
        "(devam)",
        "(tekrar)",
        "yeniden dene",
        "yeniden ilet",
        "raporunu yeniden ilet",
        "resend report",
    ] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            retry_marker = true;
            text = stripped.trim_end().to_owned();
        }
    }
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (normalized, retry_marker)
}

fn titles_overlap(existing: &str, requested: &str) -> bool {
    let prefix = requested
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    if prefix.len() < 4 {
        return false;
    }
    if existing == requested || existing.contains(requested) {
        return true;
    }
    existing.strip_prefix(&prefix).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::{normalize_retry_title, titles_overlap};

    #[test]
    fn retry_title_normalization_catches_retry_and_resend_variants() {
        let (base, marked) = normalize_retry_title("Faz 0: ince ayar + düzeltmeler (retry)");
        assert!(marked);
        assert_eq!(base, "faz 0: ince ayar + düzeltmeler");

        let (plain, plain_marked) = normalize_retry_title("Faz 0: ince ayar + düzeltmeler");
        assert!(!plain_marked);
        assert_eq!(plain, base);

        let (resend, resend_marked) = normalize_retry_title("Dalga 4 raporunu yeniden ilet");
        assert!(resend_marked);
        assert!(titles_overlap(
            "dalga 4: directx3.0/enb derin analiz",
            &resend
        ));
        assert!(!titles_overlap("dalga 40: unrelated", &resend));
        assert!(!titles_overlap("dalga 3: nextgen effects analiz", &resend));
    }
}
