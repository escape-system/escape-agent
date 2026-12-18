//! Goal prompt injection, observer-gated goal completion, and organizer goal verification.

use std::sync::Arc;

use escape_runtime::{GoalTools, ObserverBinding, RepairChannel, SubagentTools};
use escape_store::NewGoal;
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn goal_block_is_injected_into_the_instruction_prefix() {
    let harness = Harness::new(vec![text_script("ok")], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_prompt".to_owned(),
            root_id: harness.session.clone(),
            objective: "ship the goal prompt".to_owned(),
            criteria: vec!["render the block".to_owned()],
            model: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("goal row");
    harness.prompt("hi").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let instructions = requests[0].system.last().expect("instruction part");
    assert!(instructions.contains("<goal id=\"gol_prompt\""));
    assert!(instructions.contains("ship the goal prompt"));
    assert!(instructions.contains("render the block"));

    // Once a goal is marked done, redundant goal_complete / progress goal_update
    // calls from children succeed idempotently instead of failing the turn step.
    harness
        .store
        .update_goal(
            "gol_prompt",
            escape_store::GoalPatch {
                status: Some("done".to_owned()),
                ..escape_store::GoalPatch::default()
            },
        )
        .await
        .expect("mark goal done");
    let goal_registry = escape_runtime::GoalTools::new(harness.runtime.clone()).registry();
    let complete_res = goal_registry
        .get("goal_complete")
        .expect("goal_complete")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"evidence": ["msg_1"]}),
        )
        .await
        .expect("idempotent goal_complete on done goal");
    assert!(
        complete_res
            .output
            .unwrap_or_default()
            .contains("Goal is already done")
    );
    let update_res = goal_registry
        .get("goal_update")
        .expect("goal_update")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"progress": "final check complete"}),
        )
        .await
        .expect("idempotent goal_update progress on done goal");
    assert!(
        update_res
            .output
            .unwrap_or_default()
            .contains("Goal is already done")
    );
}

struct QueuedGoalObserver {
    prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    verdicts: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
}

impl escape_observer::ObserverModel for QueuedGoalObserver {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a escape_observer::ObserverConfig,
    ) -> escape_observer::BoxFuture<'a, Result<String, escape_observer::ObserverError>> {
        self.prompts.lock().expect("prompts").push(input.to_owned());
        let reply = if input.contains("\"verdict\"") {
            self.verdicts
                .lock()
                .expect("verdicts")
                .pop_front()
                .unwrap_or_else(|| json!({"verdict": "continue", "reason": "none", "evidence": []}))
                .to_string()
        } else {
            json!({"action": "none", "reason": "settled"}).to_string()
        };
        Box::pin(async move { Ok(reply) })
    }
}

async fn spawn_organizer_and_get_assistant_msg(
    harness: &Harness,
    runtime: &escape_runtime::Runtime,
) -> (String, String) {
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
        .expect("patch organizer L4 flags");
    let spawn = SubagentTools::new(runtime.clone())
        .registry()
        .get("subagent")
        .expect("subagent")
        .clone();
    let org_out = spawn
        .execute(
            &tool_context(harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "verify file",
                "prompt": "read hello.txt and report",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let org_msgs = harness
        .store
        .list_messages(escape_store::MessageQuery {
            session_id: org_id.clone(),
            limit: 50,
            order: escape_store::Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("org messages")
        .items;
    let org_assistant_msg_id = org_msgs
        .iter()
        .find(|m| m["type"] == "assistant")
        .and_then(|m| m["id"].as_str())
        .expect("organizer assistant message")
        .to_owned();
    (org_id, org_assistant_msg_id)
}

#[tokio::test]
async fn goal_complete_by_organizer_collects_tree_ids_and_reports_observer_outcome() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "read",
                "call_org_verify",
                json!({
                    "path": "hello.txt",
                    "expectation": expectation()
                }),
            ),
            text_script("organizer checked file"),
            text_script("root acknowledged"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let verdicts = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let model = Arc::new(QueuedGoalObserver {
        prompts: Arc::clone(&prompts),
        verdicts: Arc::clone(&verdicts),
    });
    let (executor, repairs) = RepairChannel::new();
    let engine = Arc::new(escape_observer::ObserverEngine::new(
        observer_config(),
        Arc::new(escape_observer::SystemClock),
        model,
        executor,
        Arc::new(RecordingNotifier::default()),
    ));
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    let (org_id, org_assistant_msg_id) =
        spawn_organizer_and_get_assistant_msg(&harness, &runtime).await;

    {
        let mut q = verdicts.lock().expect("verdicts");
        q.push_back(json!({
            "verdict": "continue",
            "reason": "needs final summary",
            "evidence": ["call_org_verify"]
        }));
        q.push_back(json!({
            "verdict": "done",
            "reason": "organizer verified",
            "evidence": [org_assistant_msg_id]
        }));
    }

    let goal_tools = GoalTools::new(runtime.clone()).registry();
    let goal_set = goal_tools.get("goal_set").expect("goal_set");
    let goal_complete = goal_tools.get("goal_complete").expect("goal_complete");
    let org_ctx = tool_context(&harness, &org_id);

    goal_set
        .execute(
            &org_ctx,
            json!({
                "objective": "verify hello.txt via organizer",
                "criteria": ["hello.txt inspected"]
            }),
        )
        .await
        .expect("goal_set");

    let first = goal_complete
        .execute(&org_ctx, json!({ "evidence": ["call_org_verify"] }))
        .await
        .expect("first goal_complete");
    let first_out = first.output.as_deref().expect("first output");
    assert!(
        first_out.contains("goal remains active")
            && first_out.contains("needs final summary")
            && !first_out.contains("will decide"),
        "expected accurate post-check rejection output, got: {first_out}"
    );

    let judge_input = prompts
        .lock()
        .expect("prompts")
        .iter()
        .find(|p| p.contains("\"verdict\""))
        .expect("judge prompt recorded")
        .clone();
    assert!(
        judge_input.contains("Evidence so far:\n- call_org_verify")
            && judge_input.contains("call_org_verify [read]"),
        "expected formatted evidence and organizer outcome in judge prompt: {judge_input}"
    );

    let second = goal_complete
        .execute(&org_ctx, json!({ "evidence": ["call_org_verify"] }))
        .await
        .expect("second goal_complete");
    let second_out = second.output.as_deref().expect("second output");
    assert!(
        second_out.contains("Goal marked done.") && second_out.contains("\"status\": \"done\""),
        "expected Goal marked done, got: {second_out}"
    );
}
