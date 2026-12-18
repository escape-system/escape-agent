//! End-to-end tool tests for `job` conveyor supervisor (`foreman`),
//! `hold`/`release`/`merge`/`split`/`schedule`/`restart`, and notification behavior.

use std::sync::{Arc, atomic::AtomicBool};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRunner, JobService, RestartHook, RunnerResult,
    SystemClock,
};
use escape_runtime::JobTools;
use serde_json::{Value, json};

use crate::support::*;

#[derive(Debug, Default)]
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

#[derive(Debug, Default)]
struct OkRunner;
impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

#[derive(Debug, Default)]
struct FlagHook(AtomicBool);
impl RestartHook for FlagHook {
    fn request_restart<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn job_tool_supports_hold_merge_split_schedule_and_restart() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let hook = Arc::new(FlagHook::default());
    let service = Arc::new(
        JobService::new(
            JobConfig::default(),
            Arc::new(OkRunner),
            Arc::new(NoopEvents),
            Arc::new(SystemClock),
        )
        .with_restart_hook(hook.clone()),
    );
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let job_tool = JobTools::new(runtime)
        .registry()
        .get("job")
        .cloned()
        .expect("job tool registered");
    let ctx = tool_context(&harness, &harness.session);

    // Queue two held jobs, merge them, then split them sequentially.
    let q1: Value = job_tool
        .execute(
            &ctx,
            json!({ "action": "queue", "command": "echo one", "hold": true }),
        )
        .await
        .expect("q1")
        .metadata
        .unwrap();
    let q2: Value = job_tool
        .execute(
            &ctx,
            json!({ "action": "queue", "command": "echo two", "hold": true }),
        )
        .await
        .expect("q2")
        .metadata
        .unwrap();
    let merged: Value = job_tool
        .execute(
            &ctx,
            json!({
                "action": "merge",
                "job_ids": [q1["id"], q2["id"]],
                "hold": true,
                "label": "pair"
            }),
        )
        .await
        .expect("merge")
        .metadata
        .unwrap();
    let merged_id = merged["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(merged["job"]["state"]["state"], "held");

    let split: Value = job_tool
        .execute(
            &ctx,
            json!({
                "action": "split",
                "job_id": merged_id,
                "commands": ["echo part1", "echo part2"],
                "sequential": true
            }),
        )
        .await
        .expect("split")
        .metadata
        .unwrap();
    assert_eq!(split["jobs"].as_array().unwrap().len(), 2);

    let scheduled = job_tool
        .execute(
            &ctx,
            json!({
                "action": "schedule",
                "prompt": "follow up",
                "delay_ms": 60_000
            }),
        )
        .await
        .expect("schedule");
    assert_eq!(
        scheduled.metadata.unwrap()["job"]["state"]["state"],
        "scheduled"
    );

    let restarted = job_tool
        .execute(
            &ctx,
            json!({
                "action": "restart",
                "reason": "test reboot",
                "resume_prompt": "keep going"
            }),
        )
        .await
        .expect("restart");
    assert_eq!(restarted.metadata.unwrap()["state"], "pending_restart");
    assert!(hook.0.load(std::sync::atomic::Ordering::SeqCst));
    service.shutdown().await;
}

#[tokio::test]
async fn root_spawning_foreman_places_coordinator_peer_at_root_level() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"flags": {"complex": {"enabled": true, "level": 1}}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "foreman",
                "description": "conveyor supervisor",
                "prompt": "supervise jobs",
                "background": true,
            }),
        )
        .await
        .expect("root spawns foreman peer coordinator");
    let foreman_id = res.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("foreman id")
        .to_owned();
    let node = harness
        .store
        .session_node(&foreman_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(node.role, "coordinator");
    assert_eq!(node.peer_id.as_deref(), Some(harness.session.as_str()));
    assert!(node.parent_id.is_none());
    assert_eq!(node.depth, 0);
}

#[tokio::test]
async fn organizer_spawning_foreman_attaches_under_root_as_coordinator() {
    let harness = Harness::new(
        vec![text_script("organizer idle"), text_script("foreman idle")],
        Arc::new(AllowAll),
        json!({"subagents": {"agents": {"foreman": {"role": "coordinator"}}}}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": { "complex": { "enabled": true, "level": 4 } }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch L4 for organizer");
    let spawn = subagent_tool(&harness, "subagent");

    let org_res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coordinate pipeline",
                "prompt": "coordinate",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_res.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    harness
        .runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("organizer settled");

    let foreman_res = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "agent": "foreman",
                "description": "conveyor gatekeeper",
                "prompt": "run verified build job",
                "background": true,
            }),
        )
        .await
        .expect("organizer spawns foreman");
    let foreman_id = foreman_res.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("foreman id")
        .to_owned();
    harness
        .runtime
        .wait_idle(&foreman_id, IDLE_WAIT)
        .await
        .expect("foreman settled");

    let node = harness
        .store
        .session_node(&foreman_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(node.role, "coordinator");
    assert_eq!(node.parent_id.as_deref(), Some(harness.session.as_str()));
    assert!(node.peer_id.is_none());
    assert_eq!(node.depth, 1);

    let session_row = harness
        .store
        .get_session(&foreman_id)
        .await
        .expect("get_session")
        .expect("present");
    assert_eq!(
        session_row
            .pointer("/metadata/coordinatorID")
            .and_then(Value::as_str),
        Some(org_id.as_str())
    );
}
