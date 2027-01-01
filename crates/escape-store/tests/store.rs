//! Integration tests for the SQLite store. Every test uses its own database
//! (in memory or under a temporary directory); no network and no real keys.

#![allow(clippy::too_many_lines)] // scenario tests read top-to-bottom on purpose

#[path = "store/audit_jobs.rs"]
mod audit_jobs;
#[path = "store/audit_queries.rs"]
mod audit_queries;
#[path = "store/audit_verify_usage.rs"]
mod audit_verify_usage;
#[path = "store/automation/mod.rs"]
mod automation;
#[path = "store/deploy_run.rs"]
mod deploy_run;
#[path = "store/deploy_run_migrations.rs"]
mod deploy_run_migrations;
#[path = "store/inbox_events.rs"]
mod inbox_events;
#[path = "store/inbox_steer.rs"]
mod inbox_steer;
#[path = "store/mission_audit_delivery.rs"]
mod mission_audit_delivery;
#[path = "store/mission_event_mirror.rs"]
mod mission_event_mirror;
#[path = "store/mission_ledger.rs"]
mod mission_ledger;
#[path = "store/mission_ledger_events.rs"]
mod mission_ledger_events;
#[path = "store/mission_ledger_migrations.rs"]
mod mission_ledger_migrations;
#[path = "store/mission_plan.rs"]
mod mission_plan;
#[path = "store/mission_support.rs"]
mod mission_support;
#[path = "store/mission_verification_projection.rs"]
mod mission_verification_projection;
#[path = "store/perf_indexes.rs"]
mod perf_indexes;
#[path = "store/projections.rs"]
mod projections;
#[path = "store/session_lifecycle.rs"]
mod session_lifecycle;
#[path = "store/verification_ledger_checkpoint_mutation.rs"]
mod verification_ledger_checkpoint_mutation;
#[path = "store/verification_ledger_migrations.rs"]
mod verification_ledger_migrations;
#[path = "store/verification_ledger_projection.rs"]
mod verification_ledger_projection;
#[path = "store/verification_ledger_support.rs"]
mod verification_ledger_support;

use escape_store::{NewMessage, NewSession, Store};
use serde_json::{Value, json};

pub(crate) fn new_session(id: &str, project: &str, directory: &str, created: i64) -> NewSession {
    NewSession {
        id: id.to_owned(),
        parent_id: None,
        project_id: project.to_owned(),
        directory: directory.to_owned(),
        title: Some(format!("title {id}")),
        agent: None,
        model: None,
        metadata: None,
        permissions: None,
        time_created: created,
    }
}

pub(crate) fn child_session(id: &str, parent: &str, created: i64) -> NewSession {
    NewSession {
        parent_id: Some(parent.to_owned()),
        ..new_session(id, "prj_1", "/tmp/one", created)
    }
}

pub(crate) fn new_message(
    session: &str,
    id: &str,
    kind: &str,
    text: &str,
    created: i64,
) -> NewMessage {
    NewMessage {
        id: id.to_owned(),
        session_id: session.to_owned(),
        kind: kind.to_owned(),
        data: json!({ "text": text }),
        time_created: created,
    }
}

pub(crate) fn ids(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|value| value["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

pub(crate) async fn seed_session(store: &Store, id: &str) -> String {
    store
        .create_session(new_session(id, "prj_1", "/tmp/one", 1_000))
        .await
        .expect("create session");
    id.to_owned()
}
