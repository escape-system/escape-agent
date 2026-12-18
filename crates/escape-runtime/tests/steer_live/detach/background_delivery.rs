//! Background subagent completion delivery and explicit background spawns.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRunner, JobService, RunnerResult, SystemClock,
};
use escape_store::{Delivery, NewInbox};
use escape_types::WaitStatus;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::helpers::{WaitForDelivery, contains_any_text};
use crate::support::*;

#[tokio::test]
async fn background_subagent_completion_reaches_the_running_turn() {
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![
                    call(
                        "call_spawn",
                        "subagent",
                        json!({
                            "agent": "general",
                            "description": "quick child",
                            "prompt": "child work",
                            "background": true,
                        }),
                    ),
                    call("call_wait", "wait_for_delivery", json!({})),
                ],
            },
            Step::Text {
                text: "child done work".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "state=\"completed\"".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |store| {
            vec![Arc::new(WaitForDelivery {
                store: Arc::clone(store),
                needle: "<subagent".to_owned(),
            })]
        },
    )
    .await;

    harness.prompt("start").await;
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "parent step one, the background child, then parent step two"
    );
    assert!(
        contains_text(&requests[2], "<subagent")
            && contains_text(&requests[2], "state=\"completed\"")
            && contains_text(&requests[2], "child done work"),
        "the step after the spawn carries the completion envelope"
    );

    let messages = harness.messages().await;
    let assistants = of_type(&messages, "assistant");
    assert_eq!(assistants.len(), 2, "parent steps only");
    assert!(
        message_text(assistants[1]).contains("mentions state=\"completed\""),
        "the turn's final answer saw the completion: {}",
        message_text(assistants[1])
    );
    let synthetic = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic.len(),
        1,
        "the completion is delivered exactly once"
    );
    assert!(message_text(synthetic[0]).contains("<subagent"));
    let synthetic_id = synthetic[0]["id"].as_str().expect("synthetic id");
    assert_eq!(
        harness.delivery_count(synthetic_id),
        1,
        "one delivery event for the completion"
    );
    assert_eq!(harness.model.calls(), 3);
    assert!(
        harness.inbox().await.is_empty(),
        "the completion was consumed mid-turn, not left for settle"
    );
}

#[tokio::test]
async fn explicit_background_spawn_ignores_a_background_request() {
    let child_gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![
                    call(
                        "call_spawn",
                        "subagent",
                        json!({
                            "agent": "general",
                            "description": "background child",
                            "prompt": "child work",
                            "background": true,
                        }),
                    ),
                    call("call_wait", "wait_for_delivery", json!({})),
                ],
            },
            Step::Echo {
                gate: Some(Arc::clone(&child_gate)),
                needle: "child work".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "state=\"completed\"".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |store| {
            vec![Arc::new(WaitForDelivery {
                store: Arc::clone(store),
                needle: "<subagent".to_owned(),
            })]
        },
    )
    .await;

    harness.prompt("start").await;
    assert_eq!(harness.next_started().await, 0);
    assert_eq!(harness.next_started().await, 1, "the child is running");

    // The explicit background wait is already detached (`canBackground:
    // false`), so the request detaches nothing and must not add a second
    // watcher.
    assert!(
        !harness
            .runtime
            .request_background(&harness.session)
            .expect("background request")
    );
    let waits = harness.runtime.waits_snapshot(&harness.session);
    assert_eq!(waits.len(), 1, "explicit background wait stays registered");
    assert_eq!(waits[0].status, escape_types::WaitStatus::Detached);
    assert!(!waits[0].can_background);

    child_gate.notify_one();
    harness.idle().await;

    let messages = harness.messages().await;
    let synthetic = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic.len(),
        1,
        "the explicit background spawn still delivers exactly once"
    );
    assert!(message_text(synthetic[0]).contains("state=\"completed\""));
    let requests = harness.model.requests();
    assert!(
        contains_any_text(&requests[2], "\"status\":\"running\""),
        "the background tool result is unchanged"
    );
}

struct ShellGateRunner {
    started: AtomicUsize,
    release: tokio::sync::Semaphore,
}

impl ShellGateRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: AtomicUsize::new(0),
            release: tokio::sync::Semaphore::new(0),
        })
    }

    fn release(&self) {
        self.release.add_permits(1);
    }
}

impl JobRunner for ShellGateRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let _permit = self.release.acquire().await.expect("test releases the job");
            RunnerResult::success()
        })
    }
}

struct NotifyJobEvents {
    store: Arc<escape_store::Store>,
}

impl JobEvents for NotifyJobEvents {
    fn changed(&self, job: &Job) {
        if !job.notify_on_finish
            || !matches!(
                job.state,
                escape_jobs::JobState::Succeeded { .. }
                    | escape_jobs::JobState::Failed { .. }
                    | escape_jobs::JobState::Cancelled
            )
        {
            return;
        }
        let Some(session) = job.notify_session_id.clone() else {
            return;
        };
        let body = format!(
            "<job-completed id=\"{}\" status=\"{}\"></job-completed>",
            job.id,
            job.state.label()
        );
        let store = Arc::clone(&self.store);
        let job_id = job.id.clone();
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_job_{job_id}_{session}"),
                    session_id: session,
                    kind: "user".to_owned(),
                    payload: json!({"text": body, "time": {"created": escape_types::now_millis()}}),
                    delivery: Delivery::Queue,
                })
                .await;
        });
    }
}

async fn wait_for_running_tool_part(harness: &Harness, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let parts: Vec<Value> = harness
            .messages()
            .await
            .iter()
            .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .filter(|part| {
                part.get("type").and_then(Value::as_str) == Some("tool")
                    && part.pointer("/state/status").and_then(Value::as_str) == Some("running")
                    && part
                        .pointer("/state/metadata/waitID")
                        .and_then(Value::as_str)
                        .is_some()
            })
            .collect();
        if parts.len() >= count {
            return parts;
        }
        assert!(
            Instant::now() < deadline,
            "running tool parts never appeared"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn foreground_shell_detach_returns_promptly_and_job_finishes_in_background() {
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![call(
                    "call_shell",
                    "shell",
                    json!({
                        "command": "echo detached-build",
                        "lane": "test-detach",
                        "timeout": 60_000,
                    }),
                )],
            },
            Step::Text {
                text: "parent continued after detach".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;
    let runner = ShellGateRunner::new();
    let service = Arc::new(JobService::new(
        JobConfig::default(),
        runner.clone(),
        Arc::new(NotifyJobEvents {
            store: Arc::clone(&harness.store),
        }),
        Arc::new(SystemClock),
    ));
    let _ = harness.runtime.clone().with_jobs(Arc::clone(&service));

    harness.prompt("start").await;
    let running = wait_for_running_tool_part(&harness, 1).await;
    let meta = running[0]
        .pointer("/state/metadata")
        .expect("running metadata");
    let wait_id = meta["waitID"].as_str().expect("waitID").to_owned();
    let job_id = meta["job"].as_str().expect("job").to_owned();
    assert_eq!(meta["status"], "running");
    assert_eq!(meta["lane"], "test-detach");
    assert_eq!(meta["subscribed"], true);
    assert_eq!(harness.next_started().await, 0);

    let waits = harness.runtime.waits_snapshot(&harness.session);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].id.as_str(), wait_id.as_str());
    assert_eq!(waits[0].kind, escape_types::WaitKind::Shell);
    assert_eq!(waits[0].target_id, job_id);
    assert_eq!(waits[0].status, WaitStatus::Foreground);
    assert!(waits[0].can_background);

    let started = Instant::now();
    assert!(
        harness
            .runtime
            .request_background(&harness.session)
            .expect("detach")
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        !harness
            .runtime
            .request_background(&harness.session)
            .expect("repeated detach")
    );
    assert_eq!(
        harness.runtime.waits_snapshot(&harness.session)[0].status,
        WaitStatus::Detached
    );

    let next = tokio::time::timeout(Duration::from_secs(1), harness.next_started())
        .await
        .expect("detached shell returned so the next step ran");
    assert_eq!(next, 1);

    let messages = harness.messages().await;
    let tool_part = messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
        .flatten()
        .find(|part| {
            part.pointer("/state/metadata/waitID")
                .and_then(Value::as_str)
                == Some(wait_id.as_str())
        })
        .expect("completed tool part");
    assert_eq!(
        tool_part.pointer("/state/status").and_then(Value::as_str),
        Some("completed")
    );
    let completed = tool_part
        .pointer("/state/metadata")
        .expect("completed metadata");
    assert_eq!(completed["status"], "running");
    assert_eq!(completed["background"], true);
    assert_eq!(completed["notify"], true);
    assert_eq!(completed["subscribed"], true);
    assert_eq!(completed["job"], job_id);

    let job = service.job(&job_id).await.expect("job");
    assert!(
        job.notify_on_finish,
        "detach must not suppress notifications"
    );
    assert_eq!(
        job.notify_session_id.as_deref(),
        Some(harness.session.as_str())
    );
    runner.release();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let inbox = harness.inbox().await;
        let in_inbox = inbox.iter().any(|item| {
            item.pointer("/payload/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<job-completed"))
        });
        let in_transcript = harness.messages().await.iter().any(|message| {
            message
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<job-completed"))
        });
        if (in_inbox || in_transcript)
            && harness.runtime.waits_snapshot(&harness.session).is_empty()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "job notice / wait settle never arrived: job={:?} waits={:?} inbox={:?}",
            service.job(&job_id).await,
            harness.runtime.waits_snapshot(&harness.session),
            harness.inbox().await
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let events = harness.sink.data("session.wait.updated");
    let statuses: Vec<&str> = events
        .iter()
        .filter_map(|event| event.pointer("/wait/status").and_then(Value::as_str))
        .collect();
    assert_eq!(statuses.first().copied(), Some("foreground"));
    assert!(statuses.contains(&"detached"));
    assert!(statuses.contains(&"completed"), "{statuses:?}");
    service.shutdown().await;
}
