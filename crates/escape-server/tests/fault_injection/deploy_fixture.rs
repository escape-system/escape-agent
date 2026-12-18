//! Temp workspace/repo fixture and deploy executor runner for scenario 7.

use std::path::PathBuf;
use std::sync::Arc;

use escape_config::load_workspace_manifest;
use escape_jobs::{DeployRunner, Job, JobState, RunnerResult};
use escape_runtime::EventSink;
use escape_runtime::job::deploy::{DeployExecutor, DeployRequest, resolve_deploy_plan};
use escape_store::{DeployRunRow, Store};
use escape_types::now_millis;
use tempfile::TempDir;

use crate::support::TestSink;

pub(crate) const BASE_MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{ "id": "escape", "root": ".", "verification": [] }],
  "livePaths": ["live/**"],
  "services": [{
    "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app"
  }]
}"#;

pub(crate) struct Fixture {
    pub(crate) _root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) sink: TestSink,
}

impl Fixture {
    pub(crate) async fn new(manifest: &str) -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).expect("work");
        let dir = work.join(".escape-agent");
        std::fs::create_dir_all(&dir).expect("manifest dir");
        std::fs::write(dir.join("workspace.json"), manifest).expect("manifest");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        Self {
            _root: root,
            work,
            store,
            sink: TestSink::default(),
        }
    }

    pub(crate) fn write(&self, relative: &str, content: &str) {
        let target = self.work.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(target, content).expect("write");
    }

    pub(crate) fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.work.join(relative)).expect("read")
    }

    pub(crate) fn mtime(&self, relative: &str) -> std::time::SystemTime {
        std::fs::metadata(self.work.join(relative))
            .expect("metadata")
            .modified()
            .expect("mtime")
    }

    pub(crate) fn plan(&self, request: &DeployRequest) -> escape_runtime::DeployPlan {
        let manifest = load_workspace_manifest(&self.work).expect("manifest");
        resolve_deploy_plan(&manifest, request).expect("plan")
    }

    pub(crate) fn job(&self, plan: &escape_runtime::DeployPlan, id: &str) -> Job {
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

    pub(crate) async fn run(
        &self,
        request: &DeployRequest,
        id: &str,
    ) -> (RunnerResult, DeployRunRow, Vec<String>) {
        let plan = self.plan(request);
        let job = self.job(&plan, id);
        self.store
            .save_deploy_run(plan.run_row(id, now_millis()))
            .await
            .expect("pending run");
        let executor = DeployExecutor::new(
            Arc::clone(&self.store),
            Arc::new(self.sink.clone()) as Arc<dyn EventSink>,
        );
        let result = executor.run(&job).await;
        let row = self
            .store
            .get_deploy_run(id)
            .await
            .expect("row query")
            .expect("row");
        let phases = self
            .sink
            .data("job.deploy.phase")
            .into_iter()
            .filter_map(|data| data["phase"].as_str().map(str::to_owned))
            .collect();
        (result, row, phases)
    }
}

pub(crate) fn request(service: &str) -> DeployRequest {
    DeployRequest {
        service_id: service.to_owned(),
        ..DeployRequest::default()
    }
}

pub(crate) fn assert_failed(result: &RunnerResult, needle: &str) {
    assert_ne!(result.exit, 0, "expected deploy failure");
    let message = result.message.clone().unwrap_or_default();
    assert!(message.contains(needle), "{message}");
}
