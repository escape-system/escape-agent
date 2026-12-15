//! Regression tests for the rework reliability invariants:
//! - Coordinator single completion delivery (`talk(kind="answer")` suppresses duplicate `<subagent>`)
//! - `Goal` ↔ `oc-jobs` verification gate (`goal_complete` blocks unverified code mutations)
//! - Goal automatic reopen on follow-up user prompts (`"Devam et"`)
//! - Transient `503`/transport delayed `oc-jobs` retry + `SessionRetryScheduled` + Stop cancellation
//! - Boot recovery auto-resume for interrupted active goals (respecting `idle_reason == "user"` and loop cap)

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use oc_jobs::{
    BoxFuture, Clock, Job, JobConfig, JobEvents, JobKind, JobRunner, JobService, JobState, NewJob,
    RunnerResult, SystemClock,
};
use oc_llm::FailureKind;
use oc_runtime::{GoalTools, Runtime, SubagentTools};
use oc_store::{Delivery, GoalPatch, NewInbox, NewMessage, NewSession, Store};
use oc_tools::ToolContext;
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

fn tool_ctx(harness: &Harness, session: &str) -> ToolContext {
    ToolContext {
        session_id: session.to_owned(),
        directory: harness.work.clone(),
        cwd: harness.work.clone(),
        cancel: None,
        whole_read: false,
    }
}

fn make_job_service() -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ))
}

#[tokio::test]
async fn coordinator_talk_answer_prevents_duplicate_subagent_completed_wake() {
    let harness = Harness::new(
        vec![
            // Organizer step 1: send answer via `talk` back to peer/parent (`to` omitted -> resolves peer/root).
            named_tool_script(
                "talk",
                "call_org_answer",
                json!({
                    "kind": "answer",
                    "text": "final synthesis ready",
                    "expectation": expectation()
                }),
            ),
            // Organizer step 2: finish cleanly after talk.
            text_script("final synthesis ready"),
            // Root turn reacting to the single wakeup.
            text_script("acknowledged once"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    let tools = SubagentTools::new(harness.runtime.clone()).registry();
    let spawn = tools.get("subagent").expect("subagent tool").clone();

    let spawn_out = spawn
        .execute(
            &tool_ctx(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coordinate task",
                "prompt": "do work and answer once",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawn_out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    // Wait for coordinator and root wake to settle.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let msgs = harness.messages().await;
        let peer_answers = msgs
            .iter()
            .filter(|m| {
                m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                    && m.pointer("/metadata/from").and_then(Value::as_str) == Some(org_id.as_str())
            })
            .count();
        let active = harness.runtime.active();
        if peer_answers >= 1 && !active.iter().any(|s| s == &harness.session || s == &org_id) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for single delivery: msgs={msgs:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Small settle grace to confirm no delayed fallback <subagent state="completed"> arrives.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let msgs = harness.messages().await;
    let peer_count = msgs
        .iter()
        .filter(|m| {
            m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                && m.pointer("/metadata/from").and_then(Value::as_str) == Some(org_id.as_str())
        })
        .count();
    let fallback_subagent_count = msgs
        .iter()
        .filter(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(org_id.as_str())
        })
        .count();

    assert_eq!(peer_count, 1, "peer answer should arrive once: {msgs:?}");
    assert_eq!(
        fallback_subagent_count, 0,
        "coordinator watcher must suppress duplicate <subagent state=\"completed\"> wake: {msgs:?}"
    );
}

#[tokio::test]
async fn goal_complete_blocks_unverified_tree_mutations_until_passing_job() {
    let service = make_job_service();
    let harness = Harness::new(
        vec![
            // Write a Rust code file inside workspace (no tests run yet).
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/widget.rs",
                    "content": "pub fn widget() -> i32 { 1 }\n",
                    "expectation": expectation()
                }),
            ),
            text_script("wrote src/widget.rs"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));

    let goal_tools = GoalTools::new(runtime.clone()).registry();
    let goal_set = goal_tools.get("goal_set").expect("goal_set");
    let goal_complete = goal_tools.get("goal_complete").expect("goal_complete");
    let goal_status = goal_tools.get("goal_status").expect("goal_status");
    let ctx = tool_ctx(&harness, &harness.session);

    goal_set
        .execute(
            &ctx,
            json!({
                "objective": "implement widget cleanly",
                "criteria": ["widget compiles and passes tests"]
            }),
        )
        .await
        .expect("goal_set");

    // Run turn that writes `src/widget.rs` (on restarted runtime with `jobs` bound).
    harness.enqueue("write widget").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    // Calling goal_complete BEFORE verification fails with VerificationRequiredError.
    let err = goal_complete
        .execute(&ctx, json!({ "evidence": ["call_write_code"] }))
        .await
        .expect_err("goal_complete must reject unverified code mutations");
    assert!(
        err.to_string().contains("VerificationRequiredError")
            && err.to_string().contains("src/widget.rs"),
        "expected unverified mutation error, got: {err}"
    );

    // Enqueue and complete a verification job on `service` for this session.
    let job_id = service
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "cargo test -p widget".to_owned(),
                cwd: harness.work.clone(),
                priority: 0,
                owner_session: Some(harness.session.clone()),
                notify_session_id: Some(harness.session.clone()),
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .expect("enqueue verification job");
    let finished = service
        .wait(&job_id, Duration::from_secs(5))
        .await
        .expect("wait verification job");
    assert!(matches!(finished.state, JobState::Succeeded { exit: 0 }));

    // Append message id so observer/goal status also sees evidence & linked jobs.
    let status_out = goal_status
        .execute(&ctx, json!({}))
        .await
        .expect("goal_status");
    let status_text = status_out.output.unwrap_or_default();
    assert!(
        status_text.contains("linkedJobs") && status_text.contains("cargo test -p widget"),
        "{status_text}"
    );

    // Ensure verification cleared `unverified_mutations`.
    let (_, unverified) = runtime.collect_tree_goal_linkage(&harness.session).await;
    assert!(
        unverified.is_empty(),
        "passing verification job should clear unverified mutations: {unverified:?}"
    );
}

#[tokio::test]
async fn user_followup_reopens_done_and_blocked_goals() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let tools = GoalTools::new(harness.runtime.clone()).registry();
    let goal_set = tools.get("goal_set").expect("goal_set");
    let ctx = tool_ctx(&harness, &harness.session);

    goal_set
        .execute(
            &ctx,
            json!({
                "objective": "finish refactor",
                "criteria": ["all tests green"]
            }),
        )
        .await
        .expect("goal_set");

    let first = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("goal");
    let first_id = first["id"].as_str().expect("id").to_owned();

    // Mark goal done as if agent prematurely closed it.
    harness
        .store
        .update_goal(
            &first_id,
            GoalPatch {
                status: Some("done".to_owned()),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("mark done");

    // Follow-up continuation prompt ("Devam et") reopens a new active goal epoch.
    harness
        .runtime
        .prepare_goal_for_user_prompt(&harness.session, "Devam et, eksik testleri bitir")
        .await;

    let reopened = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("reopened");
    assert_eq!(reopened["status"], "active");
    assert_ne!(reopened["id"].as_str().unwrap(), first_id);
    assert_eq!(reopened["objective"], "finish refactor");

    // Blocked goal also reactivates in place on any user prompt.
    let second_id = reopened["id"].as_str().unwrap().to_owned();
    harness
        .store
        .update_goal(
            &second_id,
            GoalPatch {
                status: Some("blocked".to_owned()),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("mark blocked");
    harness
        .runtime
        .prepare_goal_for_user_prompt(&harness.session, "Here is the answer")
        .await;
    let resumed = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("resumed");
    assert_eq!(resumed["id"], second_id);
    assert_eq!(resumed["status"], "active");
}

#[tokio::test]
async fn transient_503_schedules_retry_job_and_interrupt_cancels_cleanly() {
    let service = make_job_service();
    // Script enough 503 Transport failures to exhaust in-step attempts.
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));

    // Seed an assistant message or prompt directly: stream_model_attempts writes the assistant row first.
    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("actor exited");

    // Scheduled retry job must exist (`JobKind::Prompt` labeled `runtime:auto_retry`),
    // `session.retry.scheduled` and `session.status { type: "retry" }` emitted,
    // and `session.execution.failed` suppressed while recoverable retry is armed.
    assert!(
        harness.sink.has("session.retry.scheduled"),
        "expected session.retry.scheduled event, saw: {:?}",
        harness.sink.kinds()
    );
    let statuses = harness.sink.data("session.status");
    assert!(
        statuses.iter().any(|d| d["status"]["type"] == "retry"),
        "expected SessionStatus::Retry event, saw: {statuses:?}"
    );
    assert!(
        !harness.sink.has("session.execution.failed"),
        "recoverable retry must not drop to terminal failed: {:?}",
        harness.sink.kinds()
    );

    let jobs = service.jobs(None, false).await;
    let retry_job = jobs
        .iter()
        .find(|j| j.kind == JobKind::Prompt && j.label.as_deref() == Some("runtime:auto_retry"))
        .expect("scheduled auto_retry prompt job");
    assert!(matches!(retry_job.state, JobState::Scheduled { .. }));

    // Pressing Stop (`interrupt`) cancels the retry job and moves session to Idle.
    let stopped = runtime
        .interrupt(&harness.session)
        .await
        .expect("interrupt");
    assert!(stopped, "interrupt must cancel pending retry countdown");

    let cancelled = service.job(&retry_job.id).await.expect("job");
    assert!(matches!(cancelled.state, JobState::Cancelled));
    assert!(harness.sink.has("session.execution.interrupted"));
    assert!(
        harness
            .sink
            .data("session.status")
            .iter()
            .any(|d| d["status"]["type"] == "idle")
    );
}

#[tokio::test]
async fn boot_recovery_resumes_interrupted_active_goal_and_skips_user_stopped() {
    let service = make_job_service();
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = oc_types::now_millis();

    // 1. Mark primary session busy as if it crashed mid-execution with an active goal.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_crash_user".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"text": "run mission", "time": {"created": now}}),
            time_created: now,
        })
        .await
        .unwrap();
    harness
        .store
        .mark_session_busy(&harness.session, now + 5)
        .await
        .unwrap();
    harness
        .store
        .set_goal(oc_store::NewGoal {
            id: "gol_crash_active".to_owned(),
            root_id: harness.session.clone(),
            objective: "finish work across restarts".to_owned(),
            criteria: vec!["tests pass".to_owned()],
            model: None,
            time_created: now,
        })
        .await
        .unwrap();

    // 2. Create a second root session that crashed only AFTER user stopped (`idleReason = "user"`).
    let stopped_root = "ses_user_stopped_root".to_owned();
    harness
        .store
        .create_session(NewSession {
            id: stopped_root.clone(),
            parent_id: None,
            project_id: "proj_test".to_owned(),
            directory: path(&harness.work),
            title: Some("stopped".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .unwrap();
    harness
        .store
        .mark_session_idle_with_reason(&stopped_root, now + 10, "interrupted", Some("user"))
        .await
        .unwrap();
    harness
        .store
        .set_goal(oc_store::NewGoal {
            id: "gol_user_stopped".to_owned(),
            root_id: stopped_root.clone(),
            objective: "do not resume after user stop".to_owned(),
            criteria: vec!["none".to_owned()],
            model: None,
            time_created: now,
        })
        .await
        .unwrap();

    let restarted = harness.restart().with_jobs(Arc::clone(&service));
    restarted.start().await.expect("boot start + recover");

    let jobs = service.jobs(None, true).await;
    assert!(
        jobs.iter().any(|j| {
            j.kind == JobKind::Prompt
                && j.label.as_deref() == Some("runtime:recovery_resume")
                && j.notify_session_id.as_deref() == Some(harness.session.as_str())
        }),
        "expected boot recovery resume job for active crashed goal: {jobs:?}"
    );
    assert!(
        !jobs
            .iter()
            .any(|j| { j.notify_session_id.as_deref() == Some(stopped_root.as_str()) }),
        "user-stopped root must never be auto-resumed: {jobs:?}"
    );
}

#[derive(Debug)]
struct RetryTestClock(AtomicI64);

impl RetryTestClock {
    fn new(now: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(now)))
    }

    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for RetryTestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Default)]
struct PromptWakeEvents {
    store: OnceLock<Arc<Store>>,
    runtime: OnceLock<Runtime>,
}

impl JobEvents for PromptWakeEvents {
    fn changed(&self, _job: &Job) {}

    fn prompt_due(&self, job: &Job, run_number: u32, due_ms: i64) {
        let Some(sid) = job
            .notify_session_id
            .clone()
            .or_else(|| job.owner_session.clone())
        else {
            return;
        };
        let Some(prompt) = job.prompt.clone() else {
            return;
        };
        let (Some(store), Some(runtime)) = (self.store.get().cloned(), self.runtime.get().cloned())
        else {
            return;
        };
        let job_id = job.id.clone();
        let source = job
            .label
            .clone()
            .unwrap_or_else(|| "runtime:auto_retry".to_owned());
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_{job_id}_{run_number}"),
                    session_id: sid.clone(),
                    kind: "synthetic".to_owned(),
                    payload: json!({
                        "text": prompt,
                        "metadata": {
                            "source": source,
                            "jobID": job_id,
                            "runNumber": run_number,
                        },
                        "time": { "created": due_ms },
                    }),
                    delivery: Delivery::Queue,
                })
                .await;
            let _ = runtime.notify(&sid).await;
        });
    }
}

fn has_subagent_state(msgs: &[Value], child_id: &str, state: &str) -> bool {
    let needle = format!("state=\"{state}\"");
    msgs.iter().any(|m| {
        m.get("type").and_then(Value::as_str) == Some("synthetic")
            && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(child_id)
            && m.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains(&needle))
    })
}

async fn wait_for_completed_subagent_wake(harness: &Harness, child_id: &str) {
    let done_deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let msgs = harness.messages().await;
        assert!(
            !has_subagent_state(&msgs, child_id, "cancelled"),
            "retry watcher must never emit cancelled: {msgs:?}"
        );
        if has_subagent_state(&msgs, child_id, "completed") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < done_deadline,
            "timed out waiting for <subagent state=\"completed\">: {msgs:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

async fn wait_for_retry_scheduled(harness: &Harness, child_id: &str) {
    let retry_deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while !harness
        .sink
        .data("session.retry.scheduled")
        .iter()
        .any(|d| d["sessionID"].as_str() == Some(child_id))
    {
        assert!(
            tokio::time::Instant::now() < retry_deadline,
            "child pending retry was never registered: {:?}",
            harness.sink.kinds()
        );
        tokio::time::sleep(POLL).await;
    }
}

async fn assert_child_retrying_in_roster(
    roster: &std::sync::Arc<dyn oc_tools::Tool>,
    harness: &Harness,
    child_id: &str,
) {
    let roster_now = roster
        .execute(&tool_ctx(harness, &harness.session), json!({}))
        .await
        .expect("roster snapshot");
    let meta = roster_now.metadata.expect("roster meta");
    let child_row = meta["children"]
        .as_array()
        .expect("children array")
        .iter()
        .find(|row| row["id"].as_str() == Some(child_id))
        .expect("child row in roster");
    assert_eq!(child_row["retrying"], json!(true), "row={child_row:?}");
    assert_eq!(meta["counts"]["interrupted"], json!(1), "meta={meta:?}");
}

#[tokio::test]
async fn subagent_retry_preserves_watcher_and_roster_until_completion() {
    let clock = RetryTestClock::new(1_000_000);
    let events = Arc::new(PromptWakeEvents::default());
    let service = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        events.clone(),
        clock.clone(),
    ));
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: FailureKind::RateLimit,
                message: "HTTP 429 Too Many Requests".to_owned(),
            },
            text_script("worker recovered after retry"),
            text_script("parent received completed child"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let _ = events.store.set(Arc::clone(&harness.store));
    let _ = events.runtime.set(runtime.clone());

    let tools = SubagentTools::new(runtime.clone()).registry();
    let spawn = tools.get("subagent").expect("subagent").clone();
    let roster = tools.get("roster").expect("roster").clone();
    let spawned = spawn
        .execute(
            &tool_ctx(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "transient rate-limited worker",
                "prompt": "finish task",
                "background": true,
            }),
        )
        .await
        .expect("spawn child");
    let child_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("child id")
        .to_owned();

    runtime
        .wait_idle(&child_id, IDLE_WAIT)
        .await
        .expect("child parked on retry");
    wait_for_retry_scheduled(&harness, &child_id).await;

    tokio::time::sleep(Duration::from_millis(80)).await;
    let parent_msgs = harness.messages().await;
    assert!(
        !has_subagent_state(&parent_msgs, &child_id, "cancelled"),
        "pending retry must not fire premature <subagent state=\"cancelled\">: {parent_msgs:?}"
    );
    assert_child_retrying_in_roster(&roster, &harness, &child_id).await;

    let wait_runtime = runtime.clone();
    let wait_ctx = tool_ctx(&harness, &harness.session);
    let wait_task = tokio::spawn(async move {
        SubagentTools::new(wait_runtime)
            .registry()
            .get("roster")
            .expect("roster")
            .execute(&wait_ctx, json!({"wait_all": true, "wait_seconds": 10}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !wait_task.is_finished(),
        "roster(wait_all=true) must stay parked while child has a pending retry"
    );

    clock.advance(15_000);
    assert_eq!(service.tick_due().await, 1);

    let wait_res = tokio::time::timeout(EVENT_WAIT, wait_task)
        .await
        .expect("wait_all finishes after retry succeeds")
        .expect("join ok")
        .expect("roster wait_all ok");
    let final_meta = wait_res.metadata.expect("final meta");
    assert_eq!(
        final_meta["counts"]["busy"],
        json!(0),
        "meta={final_meta:?}"
    );
    assert_eq!(
        final_meta["counts"]["interrupted"],
        json!(0),
        "meta={final_meta:?}"
    );
    assert_eq!(
        final_meta["counts"]["completed"],
        json!(1),
        "meta={final_meta:?}"
    );

    wait_for_completed_subagent_wake(&harness, &child_id).await;
    let _ = runtime.wait_idle(&harness.session, IDLE_WAIT).await;
}

#[test]
fn structured_llm_http_error_preserves_status_and_retry_after_with_provider_tag() {
    let err = oc_runtime::RuntimeError::Llm(oc_llm::LlmError::Http {
        status: 429,
        message: "rate limited".to_owned(),
        retry_after_ms: Some(3_500),
    });
    let structured = err.structured();
    assert_eq!(structured.kind, "ProviderError");
    assert_eq!(structured.status, Some(429));
    assert_eq!(structured.retry_after_ms, Some(3_500));
}
