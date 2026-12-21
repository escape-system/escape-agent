//! Mission/checkpoint boot recovery (`docs/34-mission-runtime.md` §5.1.4).
//!
//! Rehydrates active missions with their plan DAG and latest checkpoint,
//! enqueues at most one recovery continuation `JobKind::Prompt` per
//! `(mission, checkpoint)` keyed by the `resume:{mission_id}:{checkpoint_id}`
//! `mission_delivery` idempotency key with a bounded crash-loop cap, and writes
//! a `"recovery"` checkpoint after scheduling. The recovery checkpoint is never
//! used as the resume key source: key selection ignores checkpoints whose
//! trigger is `"recovery"`, so a second restart after the recovery checkpoint
//! was written resolves to the same anchor and the delivery claim prevents a
//! duplicate continuation.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use escape_jobs::{Job, JobKind, JobScheduleSpec, NewJob};
use escape_store::{MissionRow, PlanNodeRow, StoredCheckpoint};
use escape_types::{MissionStatus, now_millis};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

/// Maximum recovery continuations per mission (crash-loop bound).
const MAX_MISSION_RECOVERY_RESUMES: usize = 3;
const MISSION_RECOVERY_DELAY_MS: u64 = 1_500;
const MISSION_RESUME_LABEL: &str = "runtime:mission_resume";

/// One active mission rehydrated from durable rows at boot.
pub(crate) struct RehydratedMission {
    pub(crate) mission: MissionRow,
    pub(crate) plan_nodes: Vec<PlanNodeRow>,
    /// Latest non-`recovery` checkpoint; the stable resume key source.
    pub(crate) checkpoint: Option<StoredCheckpoint>,
}

impl Runtime {
    /// Rehydrates every active mission, its plan nodes and its latest
    /// non-recovery checkpoint (the resume anchor).
    pub(crate) async fn rehydrate_active_missions(
        &self,
        sessions: &[Value],
    ) -> Result<Vec<RehydratedMission>, RuntimeError> {
        let store = &self.inner.config.store;
        let mut seen_roots = HashSet::new();
        let mut out = Vec::new();
        for session in sessions {
            let Some(root) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            let parent = session
                .get("parentID")
                .and_then(Value::as_str)
                .filter(|parent| !parent.is_empty());
            if parent.is_some() || !seen_roots.insert(root.to_owned()) {
                continue;
            }
            let Some(mission) = store.active_mission(root).await? else {
                continue;
            };
            let plan_nodes = store.list_plan_nodes(&mission.id).await?;
            let checkpoint = self.mission_resume_checkpoint(root, &mission.id).await?;
            tracing::debug!(
                mission = %mission.id,
                root = %root,
                nodes = plan_nodes.len(),
                checkpoint = checkpoint.as_ref().map(|row| row.id.as_str()),
                "rehydrated active mission at boot"
            );
            out.push(RehydratedMission {
                mission,
                plan_nodes,
                checkpoint,
            });
        }
        Ok(out)
    }

    /// Latest checkpoint for `mission_id` that is not itself a recovery
    /// checkpoint. Scanning every session in the mission's tree covers
    /// checkpoints written from a child session.
    async fn mission_resume_checkpoint(
        &self,
        root: &str,
        mission_id: &str,
    ) -> Result<Option<StoredCheckpoint>, RuntimeError> {
        let store = &self.inner.config.store;
        let tree = self.collect_tree_session_ids(root).await;
        let mut best: Option<StoredCheckpoint> = None;
        for session_id in tree {
            for row in store.checkpoints_for_session(&session_id, 200).await? {
                if row.mission_id != mission_id || row.trigger == "recovery" {
                    continue;
                }
                if best.as_ref().is_none_or(|best| row.created > best.created) {
                    best = Some(row);
                }
            }
        }
        Ok(best)
    }

    /// Schedules bounded, idempotent recovery continuations for active missions
    /// whose root session was interrupted by the restart.
    ///
    /// Must run after [`Self::schedule_boot_recovery_resumes`]: an active-goal
    /// `runtime:recovery_resume` / `runtime:auto_retry` job already targets the
    /// same root and resumes the mission, so no second mission prompt is
    /// scheduled (and no delivery key is consumed).
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn schedule_mission_recovery_resumes(
        &self,
        missions: &[RehydratedMission],
        interrupted: &[(String, Option<String>)],
        inbox_woken: &[String],
    ) {
        let Some(jobs) = self.jobs() else {
            return;
        };
        if missions.is_empty() || interrupted.is_empty() {
            return;
        }
        let mut interrupted_roots: HashSet<String> = HashSet::new();
        let mut update_roots: HashSet<String> = HashSet::new();
        for (session_id, idle_reason) in interrupted {
            if matches!(
                idle_reason.as_deref(),
                Some("user" | "superseded" | "inactivity")
            ) {
                continue;
            }
            let root = self.session_root_id(session_id).await;
            if idle_reason.as_deref() == Some("update") {
                update_roots.insert(root.clone());
            }
            interrupted_roots.insert(root);
        }
        if interrupted_roots.is_empty() {
            return;
        }
        let woken: HashSet<&str> = inbox_woken.iter().map(String::as_str).collect();
        let existing_jobs = jobs.jobs(None, true).await;
        let store = &self.inner.config.store;
        for target in missions {
            let mission = &target.mission;
            if mission.status != MissionStatus::Active.as_str() {
                continue;
            }
            let root = mission.root_session_id.as_str();
            if !interrupted_roots.contains(root) || woken.contains(root) {
                continue;
            }
            let Ok(Some(root_row)) = store.get_session(root).await else {
                continue;
            };
            if root_row
                .pointer("/time/archived")
                .is_some_and(|value| !value.is_null())
                || root_row.get("idleReason").and_then(Value::as_str) == Some("user")
            {
                continue;
            }
            if has_live_wakeup(&existing_jobs, root, &mission.id) {
                continue;
            }
            if self.is_actor_running(root)
                || self.next_deliverable(root).await.ok().flatten().is_some()
            {
                continue;
            }
            let is_planned_update = update_roots.contains(root)
                || root_row.get("idleReason").and_then(Value::as_str) == Some("update");
            let prefix = format!("resume:{}:", mission.id);
            let count = match store.count_delivery_prefix(&prefix).await {
                Ok(count) => count,
                Err(error) => {
                    tracing::warn!(mission = %mission.id, %error, "recovery delivery count failed");
                    continue;
                }
            };
            if !is_planned_update && count >= MAX_MISSION_RECOVERY_RESUMES {
                tracing::warn!(
                    mission = %mission.id,
                    count,
                    "mission recovery crash-loop cap reached; blocking mission"
                );
                if let Err(error) = self
                    .set_mission_status(
                        &mission.id,
                        MissionStatus::Blocked,
                        Some("boot recovery crash loop cap reached"),
                    )
                    .await
                {
                    tracing::warn!(mission = %mission.id, %error, "failed to block crash-looping mission");
                }
                continue;
            }
            let anchor = target
                .checkpoint
                .as_ref()
                .map_or("none", |checkpoint| checkpoint.id.as_str());
            let key = if is_planned_update {
                format!("update_resume:{}:{}:{anchor}", mission.id, now_millis())
            } else {
                format!("resume:{}:{anchor}", mission.id)
            };
            if !is_planned_update
                && store
                    .count_delivery_prefix(&key)
                    .await
                    .is_ok_and(|existing| existing > 0)
            {
                continue;
            }
            let directory = self.resolve_session_directory(root).await;
            let prompt = mission_resume_prompt(mission, target);
            let reason = format!("Mission recovery resume ({key})");
            let result = jobs
                .enqueue(
                    "prompt".to_owned(),
                    NewJob {
                        kind: JobKind::Prompt,
                        command: String::new(),
                        cwd: PathBuf::from(directory),
                        priority: 100,
                        owner_session: Some(root.to_owned()),
                        notify_session_id: Some(root.to_owned()),
                        notify_on_finish: false,
                        prompt: Some(prompt),
                        reason: Some(reason),
                        label: Some(MISSION_RESUME_LABEL.to_owned()),
                        tree_rev: None,
                        depends_on: Vec::new(),
                        hold: false,
                        schedule: Some(JobScheduleSpec {
                            delay_ms: Some(MISSION_RECOVERY_DELAY_MS),
                            ..JobScheduleSpec::default()
                        }),
                    },
                )
                .await;
            if let Err(error) = result {
                tracing::warn!(
                    mission = %mission.id,
                    key = %key,
                    %error,
                    "failed to schedule mission recovery continuation"
                );
                continue;
            }
            if let Err(error) = store
                .claim_delivery(&key, &mission.id, "out", Some(root), anchor, now_millis())
                .await
            {
                tracing::warn!(mission = %mission.id, key = %key, %error, "recovery delivery claim failed after enqueue");
            }
            let step = target
                .checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.step);
            if let Err(error) = self
                .write_checkpoint_for_mission(root, &mission.id, "recovery", step)
                .await
            {
                tracing::warn!(
                    mission = %mission.id,
                    root,
                    %error,
                    "failed to write mission recovery checkpoint"
                );
            }
        }
    }
}

fn has_live_wakeup(existing: &[Job], root: &str, mission_id: &str) -> bool {
    existing.iter().any(|job| {
        if job.state.is_terminal() {
            return false;
        }
        let touches_root = job.notify_session_id.as_deref() == Some(root)
            || job.owner_session.as_deref() == Some(root)
            || job.subscribers.iter().any(|session| session == root);
        if !touches_root {
            return false;
        }
        match job.label.as_deref() {
            Some("runtime:recovery_resume" | "runtime:auto_retry") => true,
            Some(MISSION_RESUME_LABEL) => job
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains(mission_id)),
            _ => false,
        }
    })
}

fn mission_resume_prompt(mission: &MissionRow, target: &RehydratedMission) -> String {
    let mut prompt = format!(
        "[Server Restart Recovery] Mission {} ({}) was active when the server restarted.\nObjective: {}\n",
        mission.id, mission.status, mission.objective
    );
    if let Some(checkpoint) = &target.checkpoint {
        let step = checkpoint_step(Some(checkpoint))
            .map(|step| format!(", step {step}"))
            .unwrap_or_default();
        let _ = writeln!(
            prompt,
            "Resume from checkpoint {} ({}{step}).",
            checkpoint.id, checkpoint.trigger
        );
    } else {
        prompt.push_str(
            "No prior checkpoint exists; resume from the last committed step in the durable transcript.\n",
        );
    }
    if let Some(node) = target
        .plan_nodes
        .iter()
        .find(|node| node.status == "in_progress")
        .or_else(|| target.plan_nodes.iter().find(|node| node.status == "ready"))
        .or_else(|| {
            target
                .plan_nodes
                .iter()
                .find(|node| node.status == "pending")
        })
    {
        let _ = writeln!(
            prompt,
            "Current plan node: {} ({}) — {}.",
            node.id, node.status, node.title
        );
    }
    prompt.push_str(
        "Do not re-execute tool calls that already committed in the transcript. Review durable state, active jobs (`job`), waits and subagents, then continue the remaining work and verify it before finishing.",
    );
    prompt
}

fn checkpoint_step(checkpoint: Option<&StoredCheckpoint>) -> Option<u32> {
    let checkpoint = checkpoint?;
    checkpoint.step.or_else(|| {
        checkpoint
            .state
            .get("lastCommittedStep")
            .and_then(Value::as_u64)
            .and_then(|step| u32::try_from(step).ok())
    })
}
