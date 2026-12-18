//! Typed mission state block for compaction requests and summary rows
//! (`docs/34-mission-runtime.md` §5.4.2).
//!
//! The block is built from the durable mission/ledger state (not from summary
//! prose) and is bounded so a large plan/repo/waits set cannot blow up the
//! compaction prompt. Optional fields are omitted, never `null`.

use serde_json::{Map, Value, json};

use crate::capability::EffectiveCapabilityProfile;
use crate::runtime::Runtime;
use crate::turn::budget::{BudgetPolicy, MissionBudgetLimits};
use crate::turn::step_grants;

const MAX_CONSTRAINTS: usize = 50;
const MAX_PLAN_NODES: usize = 100;
const MAX_REPOS: usize = 20;
const MAX_REPO_FILES: usize = 50;
const MAX_WAITS: usize = 20;
const MAX_JOBS: usize = 20;
const MAX_CHILDREN: usize = 20;
const MAX_CHECKPOINTS: usize = 5;

fn bounded_strings(items: &[String], limit: usize) -> Vec<String> {
    items.iter().take(limit).cloned().collect()
}

impl Runtime {
    /// Builds the bounded typed mission state block included in the compaction
    /// request and stored on the compaction row (`missionState`).
    ///
    /// Every store/ledger lookup fails soft: a missing or unreadable section
    /// degrades to its empty value with a warning so compaction can still run.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn compaction_mission_state(&self, session: &str) -> Value {
        let store = &self.inner.config.store;
        let root = self.session_root_id(session).await;
        let mission = match self.mission_for_session(session).await {
            Ok(mission) => mission,
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    %error,
                    "could not resolve mission for compaction state"
                );
                None
            }
        };
        let mut state = Map::new();
        state.insert("schemaVersion".to_owned(), json!(1));
        if let Some(mission) = &mission {
            state.insert("missionID".to_owned(), json!(mission.id));
            if !mission.objective.is_empty() {
                state.insert("objective".to_owned(), json!(mission.objective));
            }
        }

        if let Ok(Some(goal)) = store.get_goal(&root).await {
            let mut compact = Map::new();
            for key in ["id", "objective", "criteria", "status"] {
                if let Some(value) = goal.get(key) {
                    compact.insert(key.to_owned(), value.clone());
                }
            }
            if !compact.is_empty() {
                state.insert("goal".to_owned(), Value::Object(compact));
            }
        }

        let constraints = mission
            .as_ref()
            .map(|row| bounded_strings(&row.constraints, MAX_CONSTRAINTS))
            .unwrap_or_default();
        state.insert("constraints".to_owned(), json!(constraints));

        let nodes = match &mission {
            Some(mission) => match store.list_plan_nodes(&mission.id).await {
                Ok(nodes) => nodes,
                Err(error) => {
                    tracing::warn!(
                        session = %session,
                        mission = %mission.id,
                        %error,
                        "could not read plan nodes for compaction state"
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        let current_node = nodes
            .iter()
            .find(|node| node.status == "in_progress")
            .or_else(|| nodes.iter().find(|node| node.status == "ready"))
            .or_else(|| nodes.iter().find(|node| node.status == "pending"))
            .map(|node| node.id.clone());
        let node_values: Vec<Value> = nodes
            .iter()
            .take(MAX_PLAN_NODES)
            .map(|node| {
                let mut value = Map::new();
                value.insert("id".to_owned(), json!(node.id));
                value.insert("title".to_owned(), json!(node.title));
                value.insert("status".to_owned(), json!(node.status));
                value.insert("dependsOn".to_owned(), json!(node.depends_on));
                if let Some(owner) = &node.owner_session_id {
                    value.insert("ownerSessionID".to_owned(), json!(owner));
                }
                Value::Object(value)
            })
            .collect();
        let mut plan = Map::new();
        plan.insert("nodes".to_owned(), Value::Array(node_values));
        if let Some(node_id) = current_node {
            plan.insert("currentNodeID".to_owned(), json!(node_id));
        }
        if nodes.len() > MAX_PLAN_NODES {
            plan.insert("truncated".to_owned(), json!(true));
        }
        state.insert("plan".to_owned(), Value::Object(plan));

        let profile = match self.effective_capability_profile(session).await {
            Ok(profile) => profile,
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    %error,
                    "could not compute capability profile for compaction state"
                );
                EffectiveCapabilityProfile::default_for(session)
            }
        };
        let mut profile_value = Map::new();
        profile_value.insert("version".to_owned(), json!(profile.base.version));
        profile_value.insert(
            "grants".to_owned(),
            serde_json::to_value(&profile.grants).unwrap_or_else(|_| json!([])),
        );
        if !profile.protected_paths.is_empty() {
            profile_value.insert(
                "protectedPaths".to_owned(),
                serde_json::to_value(&profile.protected_paths).unwrap_or_else(|_| json!([])),
            );
        }
        if !profile.layers.is_empty() {
            let layers: Vec<Value> = profile
                .layers
                .iter()
                .take(20)
                .map(|layer| json!({ "sessionID": layer.session_id }))
                .collect();
            profile_value.insert("delegations".to_owned(), Value::Array(layers));
        }
        state.insert("capabilityProfile".to_owned(), Value::Object(profile_value));

        let limits = match &mission {
            Some(mission) => MissionBudgetLimits::from_budget(&mission.budget),
            None => MissionBudgetLimits::default(),
        };
        let policy = BudgetPolicy::from_merged(&self.inner.config.config.merged());
        let mission_grants = match &mission {
            Some(mission) => step_grants::mission_grants_recorded(self, session, &mission.id)
                .await
                .unwrap_or(0),
            None => 0,
        };
        let base_grants = step_grants::base_grants_recorded(self, session)
            .await
            .unwrap_or(0);
        let steps_used = self.current_step(session).unwrap_or(0);
        let step_cap = self.current_step_cap(session).unwrap_or(0);
        let mut budget = Map::new();
        budget.insert("stepsUsed".to_owned(), json!(steps_used));
        budget.insert("stepCap".to_owned(), json!(step_cap));
        budget.insert(
            "stepsRemaining".to_owned(),
            json!(step_cap.saturating_sub(steps_used)),
        );
        budget.insert(
            "extensionsRemaining".to_owned(),
            json!(limits.max_auto_extensions.saturating_sub(mission_grants)),
        );
        budget.insert(
            "baseExtensionsRemaining".to_owned(),
            json!(policy.max_extensions.saturating_sub(base_grants)),
        );
        budget.insert(
            "maxAutoExtensions".to_owned(),
            json!(limits.max_auto_extensions),
        );
        if let Some(max_steps) = limits.max_steps {
            budget.insert("maxSteps".to_owned(), json!(max_steps));
        }
        state.insert("budget".to_owned(), Value::Object(budget));

        let repos: Vec<Value> = self
            .mission_unverified_states(session)
            .await
            .iter()
            .take(MAX_REPOS)
            .map(|repo| {
                json!({
                    "repoRoot": repo.repo_root,
                    "snapshotHash": repo.snapshot_hash,
                    "dirtyFiles": bounded_strings(&repo.dirty_files, MAX_REPO_FILES),
                    "unverifiedFiles": bounded_strings(&repo.unverified_files, MAX_REPO_FILES),
                    "failedVerifications": bounded_strings(&repo.failed_verifications, MAX_REPO_FILES),
                })
            })
            .collect();
        state.insert("repos".to_owned(), Value::Array(repos));

        let checkpoints = store
            .checkpoints_for_session(session, 16)
            .await
            .unwrap_or_default();
        let checkpoint_values: Vec<Value> = checkpoints
            .iter()
            .take(MAX_CHECKPOINTS)
            .map(|checkpoint| {
                let mut value = Map::new();
                value.insert("id".to_owned(), json!(checkpoint.id));
                value.insert("trigger".to_owned(), json!(checkpoint.trigger));
                if let Some(step) = checkpoint.step {
                    value.insert("step".to_owned(), json!(step));
                }
                value.insert("created".to_owned(), json!(checkpoint.created));
                Value::Object(value)
            })
            .collect();
        state.insert("checkpoints".to_owned(), Value::Array(checkpoint_values));

        let waits = self.waits_snapshot(session);
        let wait_values = serde_json::to_value(&waits)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .map(|items| items.into_iter().take(MAX_WAITS).collect::<Vec<_>>())
            .unwrap_or_default();
        state.insert("activeWaits".to_owned(), Value::Array(wait_values));

        let children = store.children(session).await.unwrap_or_default();
        let active_children: Vec<String> = children
            .into_iter()
            .filter(|child| {
                matches!(child.status.as_str(), "busy" | "waiting_permission")
                    || self.is_actor_running(&child.id)
            })
            .map(|child| child.id)
            .take(MAX_CHILDREN)
            .collect();
        if !active_children.is_empty() {
            state.insert("activeChildren".to_owned(), json!(active_children));
        }
        if let Some(jobs) = self.jobs() {
            let open_jobs: Vec<String> = jobs
                .jobs(None, false)
                .await
                .into_iter()
                .filter(|job| {
                    job.owner_session.as_deref() == Some(session)
                        || job.notify_session_id.as_deref() == Some(session)
                        || job
                            .subscribers
                            .iter()
                            .any(|subscriber| subscriber == session)
                })
                .map(|job| job.id)
                .take(MAX_JOBS)
                .collect();
            if !open_jobs.is_empty() {
                state.insert("openJobs".to_owned(), json!(open_jobs));
            }
        }
        if let Some(mission) = &mission {
            if let Some(watermark) = &mission.inbox_watermark {
                state.insert("inboxWatermark".to_owned(), json!(watermark));
            }
            if let Some(watermark) = &mission.outbox_watermark {
                state.insert("outboxWatermark".to_owned(), json!(watermark));
            }
        }
        Value::Object(state)
    }
}
