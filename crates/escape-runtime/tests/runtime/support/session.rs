//! Session-tree, subagent-tool and message-inspection helpers shared by the
//! runtime integration tests.

use std::sync::Arc;

use escape_runtime::SubagentTools;
use escape_store::{NewSession, NewSessionTree, SessionQuery, Store};
use escape_tools::{Tool, ToolContext};
use serde_json::{Value, json};

use super::harness::{Harness, path};

pub(crate) fn expectation() -> Value {
    json!({
        "why": "read the greeting file",
        "expect_seconds": 5,
        "intervene_after_seconds": 7
    })
}

pub(crate) fn assistants(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
        .collect()
}

pub(crate) async fn create_child(harness: &Harness, parent: &str, id: &str, agent: &str) -> String {
    let node = harness
        .store
        .session_node(parent)
        .await
        .expect("parent node")
        .expect("parent exists");
    let parent_info = harness
        .store
        .get_session(parent)
        .await
        .expect("parent session")
        .expect("parent exists");
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: id.to_owned(),
                parent_id: Some(parent.to_owned()),
                project_id: parent_info["projectID"]
                    .as_str()
                    .unwrap_or("prj_runtime_test")
                    .to_owned(),
                directory: path(&harness.work),
                title: Some(format!("child {id}")),
                agent: Some(agent.to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: node.root_id,
                depth: node.depth + 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("child created");
    id.to_owned()
}

pub(crate) async fn create_unrelated_root(harness: &Harness, id: &str) {
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: id.to_owned(),
                parent_id: None,
                project_id: "prj_unrelated".to_owned(),
                directory: path(&harness.work),
                title: Some("unrelated".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: id.to_owned(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("unrelated root");
}

pub(crate) fn subagent_tool(harness: &Harness, name: &str) -> Arc<dyn Tool> {
    SubagentTools::new(harness.runtime.clone())
        .registry()
        .get(name)
        .cloned()
        .expect("tool registered")
}

pub(crate) fn tool_context(harness: &Harness, session: &str) -> ToolContext {
    ToolContext {
        session_id: session.to_owned(),
        directory: harness.work.clone(),
        cwd: harness.work.clone(),
        cancel: None,
        whole_read: false,
    }
}

pub(crate) async fn child_sessions(store: &Store, parent: &str) -> Vec<String> {
    store
        .list_sessions(SessionQuery {
            parent_id: Some(Some(parent.to_owned())),
            ..SessionQuery::default()
        })
        .await
        .expect("children")
        .items
        .into_iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect()
}
