//! Shared fixtures for safe deploy runtime tests: temp workspace manifest,
//! SQLite store, recording event sink, active mission and job/row builders.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use escape_jobs::{Job, JobState};
use escape_runtime::job::deploy::{DeployPlan, DeployRequest, resolve_deploy_plan};
use escape_store::{NewMission, NewMissionEvent, NewSession, NewSessionTree, Store};
use escape_types::{EventId, now_millis};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::TestSink;

pub(crate) struct Fixture {
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) live: PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) sink: TestSink,
}

pub(crate) async fn fixture(manifest: &str) -> Fixture {
    let root = tempfile::tempdir().expect("temp dir");
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    write_manifest(&work, manifest);
    let store = Arc::new(
        Store::open(root.path().join("db.sqlite"))
            .await
            .expect("store opens"),
    );
    let sink = TestSink::default();
    let live = work.join("live");
    Fixture {
        root,
        work,
        live,
        store,
        sink,
    }
}

pub(crate) fn write_manifest(work: &Path, manifest: &str) {
    let dir = work.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), manifest).expect("manifest write");
}

impl Fixture {
    pub(crate) fn write(&self, relative: &str, content: &str) {
        let path = self.work.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(path, content).expect("file write");
    }

    pub(crate) fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.work.join(relative)).expect("file read")
    }

    pub(crate) fn plan(&self, request: &DeployRequest) -> DeployPlan {
        let manifest = escape_config::load_workspace_manifest(&self.work).expect("manifest");
        resolve_deploy_plan(&manifest, request).expect("plan resolves")
    }

    #[allow(clippy::unused_self)]
    pub(crate) fn deploy_job(&self, plan: &DeployPlan, id: &str) -> Job {
        let new = plan.new_job(false);
        let now = now_millis();
        Job {
            id: id.to_owned(),
            kind: new.kind,
            lane: "deploy".to_owned(),
            command: new.command,
            cwd: new.cwd,
            priority: 0,
            owner_session: new.owner_session,
            notify_session_id: new.notify_session_id,
            notify_on_finish: true,
            prompt: None,
            reason: new.reason,
            label: new.label,
            state: JobState::Running,
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 0,
            queued_ms: now,
            started_ms: Some(now),
            finished_ms: None,
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: Some(plan.metadata()),
        }
    }

    pub(crate) async fn seed_pending_run(&self, plan: &DeployPlan, id: &str) {
        let row = plan.run_row(id, now_millis());
        self.store.save_deploy_run(row).await.expect("save run");
    }

    pub(crate) async fn seed_session_mission(&self, session: &str) -> String {
        self.store
            .create_session_with_tree(
                NewSession {
                    id: session.to_owned(),
                    parent_id: None,
                    project_id: "prj_deploy".to_owned(),
                    directory: self.work.to_string_lossy().into_owned(),
                    title: Some("deploy test".to_owned()),
                    agent: Some("engineer".to_owned()),
                    model: Some(json!({"providerID": "test", "id": "alpha"})),
                    metadata: None,
                    permissions: None,
                    time_created: now_millis(),
                },
                NewSessionTree {
                    root_id: session.to_owned(),
                    depth: 0,
                    role: "primary".to_owned(),
                    spawn_allowed: true,
                },
            )
            .await
            .expect("session created");
        let mission_id = "mis_deploy_test".to_owned();
        self.store
            .create_mission(
                NewMission {
                    id: mission_id.clone(),
                    root_session_id: session.to_owned(),
                    parent_mission_id: None,
                    status: "active".to_owned(),
                    objective: "deploy test".to_owned(),
                    constraints: Vec::new(),
                    capability_profile: json!({"version": 1, "grants": []}),
                    budget: json!({}),
                    created: now_millis(),
                },
                NewMissionEvent {
                    id: EventId::new().into_inner(),
                    kind: "mission.created".to_owned(),
                    created: now_millis(),
                    session_id: Some(session.to_owned()),
                    actor_session_id: None,
                    repo_root: None,
                    snapshot_hash: None,
                    data: json!({"rootSessionID": session, "status": "active"}),
                },
            )
            .await
            .expect("mission created");
        mission_id
    }
}

pub(crate) fn sse_phases(sink: &TestSink) -> Vec<String> {
    sink.data("job.deploy.phase")
        .iter()
        .filter_map(|data| data.get("phase").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

pub(crate) async fn ledger_phases(store: &Store, mission_id: &str) -> Vec<(String, Value)> {
    store
        .mission_events(mission_id, 0, 200)
        .await
        .expect("mission events")
        .into_iter()
        .filter(|event| event.kind == "deploy.phase")
        .map(|event| {
            let phase = event
                .data
                .get("phase")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (phase, event.data)
        })
        .collect()
}

pub(crate) fn assert_no_nulls(value: &Value) {
    match value {
        Value::Null => panic!("wire JSON must omit optionals, found null: {value}"),
        Value::Array(items) => items.iter().for_each(assert_no_nulls),
        Value::Object(map) => map.values().for_each(assert_no_nulls),
        _ => {}
    }
}
