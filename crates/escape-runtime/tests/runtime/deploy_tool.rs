//! `job` tool `action:"deploy"` wiring: auto-registers the real executor,
//! persists the pending row synchronously and releases the held deploy job.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRunner, JobService, JobState, RunnerResult,
    SystemClock,
};
use escape_runtime::JobTools;
use serde_json::json;

use crate::support::*;

struct OkRunner;
impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

#[tokio::test]
async fn job_tool_deploy_action_runs_safe_deploy() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        let dir = work.join(".escape-agent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("workspace.json"),
            r#"{"version":1,"repos":[{"id":"escape","root":".","verification":[]}],"livePaths":["live/**"],"services":[{"id":"api","repoID":"escape","livePath":"live","artifactPath":"dist/app"}]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(work.join("dist")).unwrap();
        std::fs::write(work.join("dist/app"), "tool-new").unwrap();
        std::fs::create_dir_all(work.join("live")).unwrap();
        std::fs::write(work.join("live/app"), "tool-old").unwrap();
    })
    .await;
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ));
    assert!(!jobs.has_deploy_runner());
    let runtime = harness.runtime.clone().with_jobs(Arc::clone(&jobs));
    let tool = JobTools::new(runtime)
        .registry()
        .get("job")
        .cloned()
        .expect("job tool");
    let ctx = tool_context(&harness, &harness.session);
    let result = tool
        .execute(&ctx, json!({"action": "deploy", "serviceID": "api"}))
        .await
        .expect("deploy action");
    let meta = result.metadata.expect("metadata");
    assert_eq!(meta["subscribed"], true);
    let id = meta["job"]["id"].as_str().expect("job id").to_owned();
    assert_eq!(meta["job"]["kind"], "deploy");
    assert!(jobs.has_deploy_runner(), "tool registers the real executor");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(job) = jobs.job(&id).await
            && job.state.is_terminal()
        {
            assert!(matches!(job.state, JobState::Succeeded { .. }), "{job:?}");
            break;
        }
        assert!(Instant::now() < deadline, "deploy job did not finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(harness.work.join("live/app").metadata().unwrap().len(), 8);
    assert_eq!(
        std::fs::read_to_string(harness.work.join("live/app")).unwrap(),
        "tool-new"
    );
    let err = tool
        .execute(&ctx, json!({"action": "deploy"}))
        .await
        .expect_err("missing serviceID");
    assert!(
        err.message
            .contains("missing required argument `serviceID`")
    );
    jobs.shutdown().await;
}

#[tokio::test]
async fn job_tool_deploy_rejects_unconfigured_manifest() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ));
    let runtime = harness.runtime.clone().with_jobs(Arc::clone(&jobs));
    let tool = JobTools::new(runtime)
        .registry()
        .get("job")
        .cloned()
        .expect("job tool");
    let err = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"action": "deploy", "serviceID": "api"}),
        )
        .await
        .expect_err("unconfigured manifest");
    assert!(err.message.contains("manifest"), "{}", err.message);
    assert!(!jobs.has_deploy_runner());
    jobs.shutdown().await;
}
