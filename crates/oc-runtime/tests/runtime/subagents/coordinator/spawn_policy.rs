//! Organizer tool-permission denials and coordinator spawn key/model policy.

use std::sync::Arc;

use oc_runtime::SubagentTools;
use serde_json::json;

use super::helpers::chat_entry;
use crate::support::*;

#[tokio::test]
async fn organizer_denies_lane_queue_while_allowing_lane_status() {
    #[derive(Debug)]
    struct DummyEvents;
    impl oc_jobs::JobEvents for DummyEvents {
        fn changed(&self, _job: &oc_jobs::Job) {}
    }
    #[derive(Debug)]
    struct DummyRunner;
    impl oc_jobs::JobRunner for DummyRunner {
        fn run<'a>(
            &'a self,
            _job: &'a oc_jobs::Job,
        ) -> oc_jobs::BoxFuture<'a, oc_jobs::RunnerResult> {
            Box::pin(async { oc_jobs::RunnerResult::success() })
        }
    }

    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_spawn_org",
                json!({
                    "agent": "organizer",
                    "description": "coord",
                    "prompt": "test job permission",
                    "background": false,
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "job",
                "call_org_queue",
                json!({
                    "action": "queue",
                    "command": "echo bypass",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "job",
                "call_org_status",
                json!({
                    "action": "status",
                    "expectation": expectation(),
                }),
            ),
            text_script("organizer finished"),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let jobs = Arc::new(oc_jobs::JobService::new(
        oc_jobs::JobConfig::default(),
        Arc::new(DummyRunner),
        Arc::new(DummyEvents),
        Arc::new(oc_jobs::SystemClock),
    ));
    let runtime = harness.restart().with_jobs(jobs);
    runtime.start().await.expect("start");
    harness.enqueue("spawn organizer").await;
    runtime.notify(&harness.session).await.expect("notify root");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(
        failures.len(),
        1,
        "only lane(queue) must be denied for organizer: {failures:?}"
    );
    assert_eq!(failures[0]["id"], "call_org_queue");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    assert_eq!(failures[0]["executed"], false);

    let successes = harness.sink.data("session.tool.success");
    assert!(
        successes.iter().any(|s| s["id"] == "call_org_status"),
        "organizer retains lane(status): {successes:?}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn coordinator_spawns_distribute_healthy_keys_and_continue_rotates_model_and_key() {
    use std::collections::HashSet;

    let harness = Harness::new(
        vec![
            text_script("organizer initialized"),
            text_script("worker 1 first turn"),
            text_script("worker 2 first turn"),
            text_script("worker 1 rotated to beta on cred_test_2"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": false, "max_children": 4 },
            "agents": {
                "organizer": { "model": "test/alpha" }
            },
            "models": {
                "chain": ["test/beta", "test/alpha"]
            }
        }),
        None,
    )
    .await;
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "unlisted": chat_entry("unlisted", "Unlisted", None, true, 100_000),
            }
        }
    });
    harness.config.catalog.replace(
        oc_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, secret, active) in [
        ("cred_test_1", "sk-coord-1", true),
        ("cred_test_2", "sk-coord-2", false),
    ] {
        harness
            .store
            .create_credential(oc_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: "test".to_owned(),
                label: Some(id.to_owned()),
                value: json!({"type": "key", "key": secret}),
                active: Some(active),
            })
            .await
            .expect("cred");
    }
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_test_1"
                })),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("pin root session model+key");

    let registry = SubagentTools::new(harness.runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let org_out = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "role": "coordinator",
                "description": "spawn organizer",
                "prompt": "initialize coordinator",
                "background": false,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_out.metadata.expect("org meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    // Coordinator spawns two workers omitting `key`: must distribute across both
    // healthy keys rather than inheriting the coordinator/parent's single pinned key.
    let w1_out = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "description": "worker one",
                "prompt": "task 1",
                "background": false,
            }),
        )
        .await
        .expect("spawn worker 1");
    let w1_id = w1_out.metadata.expect("w1 meta")["sessionID"]
        .as_str()
        .expect("w1 id")
        .to_owned();

    let _w2_out = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "description": "worker two",
                "prompt": "task 2",
                "background": false,
            }),
        )
        .await
        .expect("spawn worker 2");

    let initial_worker_keys: HashSet<String> = harness.model.requests()[1..=2]
        .iter()
        .filter_map(|req| req.options.api_key.clone())
        .collect();
    assert_eq!(
        initial_worker_keys,
        HashSet::from(["sk-coord-1".to_owned(), "sk-coord-2".to_owned()]),
        "coordinator spawns must distribute healthy keys instead of pinning one parent key"
    );

    // Unlisted model rotation via `sessionID` continuation must still obey coordinator allowlist.
    let err = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "sessionID": w1_id,
                "description": "disallowed model rotation",
                "model": "test/unlisted",
                "prompt": "should be rejected",
                "background": false,
            }),
        )
        .await
        .expect_err("unlisted model on continue_child must be blocked");
    assert!(err.message.contains("ModelPolicyError"), "{}", err.message);

    // Valid rotation via `sessionID`: switches model, credential, agent, lane, and group cleanly.
    let rotated = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "sessionID": w1_id,
                "description": "rotate worker 1",
                "model": "test/beta",
                "key": "cred_test_2",
                "agent": "explore",
                "lane": "cargo",
                "group": "rot-wave",
                "prompt": "continue with rotated model and key",
                "background": false,
            }),
        )
        .await
        .expect("continue_child rotation succeeds");
    assert!(
        rotated
            .output
            .as_deref()
            .unwrap_or_default()
            .contains("beta")
    );

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[3].model.model.model_id, "beta");
    assert_eq!(requests[3].options.api_key.as_deref(), Some("sk-coord-2"));

    let row = harness
        .store
        .get_session(&w1_id)
        .await
        .expect("get worker 1")
        .expect("worker 1 exists");
    assert_eq!(row["agent"], "explore");
    assert_eq!(row["model"]["id"], "beta");
    assert_eq!(row["model"]["credentialID"], "cred_test_2");
    assert_eq!(row["metadata"]["lane"], "cargo");
    assert_eq!(row["metadata"]["group"], "rot-wave");
    assert_eq!(row["metadata"]["coordinatorID"], org_id);
}
