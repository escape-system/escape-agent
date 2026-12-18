//! Integration tests for the subagent tree, goals, observations and repairs.

#[path = "agentic/goals.rs"]
mod goals;
#[path = "agentic/observations.rs"]
mod observations;
#[path = "agentic/peers.rs"]
mod peers;
#[path = "agentic/tree.rs"]
mod tree;

use escape_store::{NewGoal, NewObservation, NewRepair, NewSession};
use serde_json::Value;

pub(crate) fn session(
    id: &str,
    parent: Option<&str>,
    created: i64,
    agent: Option<&str>,
    model: Option<Value>,
) -> NewSession {
    NewSession {
        id: id.to_owned(),
        parent_id: parent.map(str::to_owned),
        project_id: "prj_1".to_owned(),
        directory: "/tmp/one".to_owned(),
        title: None,
        agent: agent.map(str::to_owned),
        model,
        metadata: None,
        permissions: None,
        time_created: created,
    }
}

pub(crate) fn goal(id: &str, created: i64) -> NewGoal {
    NewGoal {
        id: id.to_owned(),
        root_id: "ses_root".to_owned(),
        objective: "ship the store".to_owned(),
        criteria: vec!["tests pass".to_owned(), "docs updated".to_owned()],
        model: Some("anthropic/claude".to_owned()),
        time_created: created,
    }
}

pub(crate) fn observation(id: &str, started: i64) -> NewObservation {
    NewObservation {
        id: id.to_owned(),
        root_id: "ses_root".to_owned(),
        session_id: "ses_root".to_owned(),
        tool_call_id: format!("call_{id}"),
        tool: "shell".to_owned(),
        why: "run the focused test".to_owned(),
        expect_s: 90,
        intervene_s: 150,
        started,
        parent_call: None,
        synthetic: false,
    }
}

pub(crate) fn repair(id: &str, created: i64) -> NewRepair {
    NewRepair {
        id: id.to_owned(),
        root_id: "ses_root".to_owned(),
        target_id: "ses_root".to_owned(),
        kind: "retry_tool".to_owned(),
        reason: "timed out".to_owned(),
        args_hash: "abc123".to_owned(),
        attempt: 1,
        time_created: created,
    }
}
