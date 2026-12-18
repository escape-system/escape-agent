use std::path::PathBuf;
use std::sync::Arc;

use escape_config::ConfigService;
use escape_jobs::{Job, JobKind, JobRunner, JobState};
use escape_store::Store;
use escape_tools::sandbox::ShellSandboxMode;
use escape_tools::util;

use super::ProcessJobRunner;

fn test_job(command: &str) -> Job {
    Job {
        id: format!("job_{:016x}", util::unique()),
        kind: JobKind::Command,
        lane: "cargo:test".to_owned(),
        command: command.to_owned(),
        cwd: std::env::temp_dir(),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        state: JobState::Queued,
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: 0,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        tree_rev: None,
        subscribers: Vec::new(),
        metadata: None,
    }
}

#[tokio::test]
async fn failing_pipeline_fails_the_job() {
    let runner = ProcessJobRunner::unbound();
    let result = runner.run(&test_job("exit 3 | cat")).await;
    assert_eq!(result.exit, 3, "{result:?}");
}

#[tokio::test]
async fn succeeding_pipeline_succeeds_the_job() {
    let runner = ProcessJobRunner::unbound();
    let result = runner.run(&test_job("true | true")).await;
    assert_eq!(result.exit, 0, "{result:?}");
}

#[tokio::test]
async fn bound_context_resolves_sandbox_policy_and_session_environment() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("escape.json"),
        r#"{"tools": {"sandbox": "no-net", "writable_paths": ["/tmp/extra"], "scrub_secrets": true}}"#,
    )
    .unwrap();
    let cfg = ConfigService::load(escape_config::LoadOptions::new(dir.path())).unwrap();
    let store = Arc::new(Store::open_memory().await.unwrap());
    let now = escape_types::now_millis();
    store
        .create_session(escape_store::NewSession {
            id: "ses_job_env".to_owned(),
            project_id: "proj_job".to_owned(),
            parent_id: None,
            directory: dir.path().to_string_lossy().into_owned(),
            title: None,
            agent: Some("engineer".to_owned()),
            model: None,
            metadata: Some(serde_json::json!({
                "environment": { "CUSTOM_BUILD_FLAG": "strict" }
            })),
            permissions: None,
            time_created: now,
        })
        .await
        .unwrap();

    let runner = ProcessJobRunner::unbound();
    runner.bind_context(cfg.into(), store);
    let (sandbox, writable, scrub, env) =
        runner.resolve_execution_policy(Some("ses_job_env")).await;
    assert_eq!(
        sandbox,
        ShellSandboxMode::from_config_str("no-net").expect("no-net mode")
    );
    assert_eq!(writable, vec![PathBuf::from("/tmp/extra")]);
    assert!(scrub);
    assert_eq!(
        env.get("CUSTOM_BUILD_FLAG").map(String::as_str),
        Some("strict")
    );
}
