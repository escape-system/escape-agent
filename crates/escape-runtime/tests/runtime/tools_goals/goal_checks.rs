//! Goal-check requests: observer wiring, transitioned done goals, and prompt hygiene.

use std::sync::Arc;

use escape_runtime::{ObserverBinding, RepairChannel};
use escape_store::NewGoal;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn goal_check_without_a_goal_still_calls_the_observer() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let model = FixedObserverModel::text(&json!({"action": "none"}));
    let engine = observer_engine(Arc::clone(&model), notifier, executor);
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");
    assert!(
        harness
            .store
            .get_goal(&harness.session)
            .await
            .expect("goal lookup")
            .is_none(),
        "the root has no goal"
    );

    runtime
        .request_goal_check(&harness.session)
        .await
        .expect("check runs without a goal");
    assert_eq!(
        model.calls(),
        1,
        "check_now is invoked even when the root has no goal"
    );
}

#[tokio::test]
async fn goal_check_without_an_observer_is_a_config_error() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    assert!(harness.runtime.observer().is_none());
    assert!(harness.runtime.lanes().is_none());
    let error = harness
        .runtime
        .request_goal_check(&harness.session)
        .await
        .expect_err("no observer is configured");
    assert!(matches!(error, escape_runtime::RuntimeError::Config(_)));
}

struct GoalThenCheckObserver {
    prompts: std::sync::Mutex<Vec<String>>,
    root_id: String,
}

impl escape_observer::ObserverModel for GoalThenCheckObserver {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a escape_observer::ObserverConfig,
    ) -> escape_observer::BoxFuture<'a, Result<String, escape_observer::ObserverError>> {
        self.prompts.lock().expect("prompts").push(input.to_owned());
        let reply = if input.contains("\"verdict\"") {
            json!({
                "verdict": "done",
                "reason": "verified done",
                "evidence": [self.root_id],
            })
            .to_string()
        } else {
            json!({"action": "none", "reason": "settled"}).to_string()
        };
        Box::pin(async move { Ok(reply) })
    }
}

#[tokio::test]
async fn request_goal_check_skips_redundant_check_now_after_terminal_transition() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_sync_check".to_owned(),
            root_id: harness.session.clone(),
            objective: "finish cleanly".to_owned(),
            criteria: vec!["criterion one".to_owned()],
            model: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("goal row");

    let model = Arc::new(GoalThenCheckObserver {
        prompts: std::sync::Mutex::new(Vec::new()),
        root_id: harness.session.clone(),
    });
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let engine = Arc::new(escape_observer::ObserverEngine::new(
        observer_config(),
        Arc::new(escape_observer::SystemClock),
        model.clone(),
        executor,
        notifier,
    ));
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    runtime
        .request_goal_check(&harness.session)
        .await
        .expect("request_goal_check succeeds");

    let prompt_count = model.prompts.lock().expect("prompts").len();
    assert_eq!(
        prompt_count, 1,
        "redundant check_now must be skipped after check_goal transitions the goal to terminal"
    );
    let stored = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("stored goal");
    assert_eq!(stored["status"], "done");
}

#[tokio::test]
async fn fresh_turn_omits_already_terminal_goal_from_prompt() {
    let harness = Harness::new(
        vec![text_script("fresh prompt ok")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_old_done".to_owned(),
            root_id: harness.session.clone(),
            objective: "old completed campaign".to_owned(),
            criteria: vec!["old item".to_owned()],
            model: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("goal row");
    harness
        .store
        .update_goal(
            "gol_old_done",
            escape_store::GoalPatch {
                status: Some("done".to_owned()),
                ..escape_store::GoalPatch::default()
            },
        )
        .await
        .expect("mark done");

    harness.prompt("git push now").await;

    let reqs = harness.model.requests();
    assert_eq!(reqs.len(), 1);
    let sys = reqs[0].system.join("\n");
    assert!(
        !sys.contains("gol_old_done"),
        "already-terminal goals must not pollute fresh unrelated turns: {sys}"
    );
}
