//! Tool schemas, spawn permission filtering, and grouped spawn metadata.

use std::sync::Arc;

use escape_runtime::SubagentTools;
use escape_store::{Delivery, NewInbox, NewSession, NewSessionTree};
use escape_types::MessageId;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn subagent_schemas_match_the_documented_keys() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let registry = SubagentTools::new(harness.runtime.clone()).registry();
    let keys = |name: &str| -> Vec<String> {
        let mut keys: Vec<String> = registry.get(name).expect("tool").schema()["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(
        keys("subagent"),
        [
            "agent",
            "allow_peers",
            "background",
            "capabilities",
            "description",
            "force_new",
            "group",
            "key",
            "lane",
            "model",
            "partition_count",
            "partition_index",
            "partitions",
            "prompt",
            "role",
            "sessionID",
            "spawn"
        ]
    );
    assert_eq!(
        keys("talk"),
        ["kind", "reply_to", "request_reply", "text", "to", "topic"]
    );
    assert_eq!(
        keys("roster"),
        [
            "include_completed",
            "session_ids",
            "wait_all",
            "wait_seconds"
        ]
    );
    assert_eq!(
        keys("session_write"),
        [
            "delivery",
            "interrupt",
            "kind",
            "reply_to",
            "session_id",
            "text",
            "topic"
        ]
    );
    assert_eq!(
        keys("digest"),
        [
            "limit",
            "max_tokens",
            "offset",
            "question",
            "raw",
            "session_id",
            "tool_call_id"
        ]
    );
    assert_eq!(
        keys("subagent_model"),
        ["agent", "apply_to_existing", "key", "model", "session_ids"]
    );
    let subagent = registry.get("subagent").expect("subagent").schema();
    assert_eq!(subagent["required"], json!(["prompt"]));
    let agent = subagent["properties"]["agent"]
        .as_object()
        .expect("agent schema");
    let agent_description = agent["description"].as_str().expect("agent description");
    assert!(
        agent_description.contains("general"),
        "spawnable agents are named: {agent_description}"
    );
    assert!(
        subagent["properties"]["description"]["type"] == "string"
            && subagent["properties"]["prompt"]["type"] == "string"
    );
    assert_eq!(subagent["additionalProperties"], false);
    assert_eq!(
        subagent["properties"]["role"]["enum"],
        json!(["worker", "coordinator"])
    );
}

#[tokio::test]
async fn subagent_tool_is_filtered_out_for_agents_that_cannot_spawn() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let session = "ses_explore_root".to_owned();
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_runtime_test".to_owned(),
                directory: path(&harness.work),
                title: Some("explore root".to_owned()),
                agent: Some("explore".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: session.clone(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("explore session");
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "hi", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness.runtime.notify(&session).await.expect("notify");
    harness
        .runtime
        .wait_idle(&session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(
        !names.contains(&"subagent"),
        "the explore agent denies `subagent`: {names:?}"
    );
    assert!(
        names.contains(&"read"),
        "unrelated tools still reach the explore agent: {names:?}"
    );
}

#[tokio::test]
async fn subagent_spawn_records_group_in_metadata() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let tool = subagent_tool(&harness, "subagent");
    let result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "grouped worker",
                "prompt": "do work",
                "background": true,
                "group": "wave-alpha",
                "lane": "cargo"
            }),
        )
        .await
        .expect("spawn grouped subagent");
    let output = result.output.expect("output");
    assert!(output.contains("\"status\":\"running\""));

    let children = harness
        .store
        .children(&harness.session)
        .await
        .expect("children");
    assert_eq!(children.len(), 1);
    let child_id = &children[0].id;
    let session = harness
        .store
        .get_session(child_id)
        .await
        .expect("get session")
        .expect("session exists");
    let metadata = session.get("metadata").expect("metadata exists");
    assert_eq!(metadata["group"], "wave-alpha");
    assert_eq!(metadata["lane"], "cargo");
}
