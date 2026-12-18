//! Typed checkpoint state builder (`docs/34-mission-runtime.md` §5.1.3).
//!
//! Persists the mission state required to recover after kill -9: goal,
//! constraints, plan DAG/current node, capability profile, budget, per-repo
//! unverified ledger state, active waits, open jobs, active children and
//! watermarks. Optional fields are omitted, never `null`.

use escape_types::CapabilityProfile;
use serde_json::{Map, Value, json};

use crate::runtime::{Runtime, RuntimeError};

use super::{default_budget, default_capability_profile};

impl Runtime {
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn mission_checkpoint_state(
        &self,
        session: &str,
        mission_id: Option<&str>,
        trigger: &str,
        step: Option<u32>,
    ) -> Result<Value, RuntimeError> {
        let store = &self.inner.config.store;
        let root = self.session_root_id(session).await;
        let mission = match mission_id {
            Some(id) => store.get_mission(id).await?,
            None => None,
        };
        let mut state = Map::new();
        state.insert("schemaVersion".to_owned(), json!(1));
        state.insert("trigger".to_owned(), json!(trigger));
        if let Some(step) = step {
            state.insert("step".to_owned(), json!(step));
            state.insert("lastCommittedStep".to_owned(), json!(step));
        }
        if let Some(goal) = store.get_goal(&root).await? {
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
            .map(|row| row.constraints.clone())
            .unwrap_or_default();
        state.insert("constraints".to_owned(), json!(constraints));
        let nodes = match mission.as_ref() {
            Some(row) => store.list_plan_nodes(&row.id).await?,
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
        state.insert("plan".to_owned(), Value::Object(plan));

        let profile = mission
            .as_ref()
            .and_then(|row| {
                serde_json::from_value::<CapabilityProfile>(row.capability_profile.clone()).ok()
            })
            .unwrap_or_else(default_capability_profile);
        state.insert(
            "capabilityProfile".to_owned(),
            serde_json::to_value(&profile)
                .unwrap_or_else(|_| json!({ "version": 1, "grants": [] })),
        );

        let budget_json = mission
            .as_ref()
            .map_or_else(default_budget, |row| row.budget.clone());
        let max_extensions = budget_json
            .get("maxAutoExtensions")
            .and_then(Value::as_u64)
            .unwrap_or(2);
        let used_extensions = budget_json
            .get("extensionsUsed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let steps_used = step.or_else(|| self.current_step(session)).unwrap_or(0);
        let step_cap = self.current_step_cap(session).unwrap_or(0);
        state.insert(
            "budget".to_owned(),
            json!({
                "stepsUsed": steps_used,
                "stepCap": step_cap,
                "extensionsRemaining": max_extensions.saturating_sub(used_extensions),
            }),
        );

        let repos: Vec<Value> = self
            .mission_unverified_states(session)
            .await
            .into_iter()
            .map(|repo| {
                json!({
                    "repoRoot": repo.repo_root,
                    "snapshotHash": repo.snapshot_hash,
                    "dirtyFiles": repo.dirty_files,
                    "unverifiedFiles": repo.unverified_files,
                    "failedVerifications": repo.failed_verifications,
                })
            })
            .collect();
        state.insert("repos".to_owned(), Value::Array(repos));

        let waits = self.waits_snapshot(session);
        state.insert(
            "activeWaits".to_owned(),
            serde_json::to_value(&waits).unwrap_or_else(|_| json!([])),
        );

        let children = store.children(session).await?;
        let active_children: Vec<String> = children
            .into_iter()
            .filter(|child| {
                matches!(child.status.as_str(), "busy" | "waiting_permission")
                    || self.is_actor_running(&child.id)
            })
            .map(|child| child.id)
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
        Ok(Value::Object(state))
    }
}
