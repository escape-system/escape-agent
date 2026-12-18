//! Verification recipe scoping through a single workspace-root manifest with
//! multi-repo `repos[].verification` entries (`docs/34-mission-runtime.md`
//! §5.3.2, §6.1).

use std::sync::Arc;
use std::time::Instant;

use serde_json::json;

use crate::support::*;
use crate::verify_async_support::*;

async fn wait_passed(
    harness: &Harness,
    repo: &str,
    snapshot_hash: &str,
) -> escape_store::VerificationRecordRow {
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let rows = harness
            .store
            .list_verifications(Some(repo), Some(snapshot_hash), None, 20)
            .await
            .unwrap_or_default();
        if let Some(row) = rows.into_iter().find(|row| row.status == "passed") {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for passed row on {repo}@{snapshot_hash}"
        );
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn workspace_root_manifest_repo_verification_routes_by_repo_root() {
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_manifest_a",
                json!({
                    "path": "repo_a/src/a.rs",
                    "content": "pub fn a() -> i32 { 1 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "write",
                "call_write_manifest_b",
                json!({
                    "path": "repo_b/src/b.rs",
                    "content": "pub fn b() -> i32 { 2 }\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("both repo manifests edited"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            for repo in ["repo_a", "repo_b"] {
                let root = work.join(repo);
                std::fs::create_dir_all(root.join("src")).unwrap();
                std::fs::write(
                    root.join("Cargo.toml"),
                    format!("[package]\nname = \"{repo}\"\n"),
                )
                .unwrap();
            }
            let manifest = json!({
                "version": 1,
                "repos": [
                    {
                        "id": "repo_a",
                        "root": "repo_a",
                        "verification": [{
                            "id": "verify-a",
                            "command": "echo a",
                            "scope": "root"
                        }]
                    },
                    {
                        "id": "repo_b",
                        "root": "repo_b",
                        "verification": [{
                            "id": "verify-b",
                            "command": "echo b",
                            "scope": "root"
                        }]
                    }
                ]
            })
            .to_string();
            write_manifest(work, &manifest);
        },
    )
    .await;
    let service = service_with_runner(Arc::clone(&harness.store), Arc::new(OkRunner));
    harness.runtime = harness.restart().with_jobs(Arc::clone(&service));

    harness.prompt("edit both repos").await;
    assert_eq!(harness.sink.count("verification.queued"), 2);
    let queued = harness.sink.data("verification.queued");
    let repo_a = harness.work.join("repo_a").to_string_lossy().into_owned();
    let repo_b = harness.work.join("repo_b").to_string_lossy().into_owned();
    let event_a = queued
        .iter()
        .find(|event| event["recipeID"] == "verify-a")
        .expect("repo A queued event");
    let event_b = queued
        .iter()
        .find(|event| event["recipeID"] == "verify-b")
        .expect("repo B queued event");
    assert_eq!(event_a["repoRoot"], repo_a);
    assert_eq!(event_b["repoRoot"], repo_b);

    let jobs = service.jobs(None, true).await;
    assert_eq!(jobs.len(), 2, "{jobs:?}");
    let job_a = jobs
        .iter()
        .find(|job| job.label.as_deref() == Some("verify:verify-a"))
        .expect("repo A job");
    let job_b = jobs
        .iter()
        .find(|job| job.label.as_deref() == Some("verify:verify-b"))
        .expect("repo B job");
    assert_eq!(job_a.cwd, harness.work.join("repo_a"));
    assert_eq!(job_b.cwd, harness.work.join("repo_b"));
    assert_eq!(job_a.command, "echo a");
    assert_eq!(job_b.command, "echo b");
    assert_eq!(
        job_a.metadata.as_ref().unwrap()["verification"]["repoRoot"],
        repo_a
    );
    assert_eq!(
        job_b.metadata.as_ref().unwrap()["verification"]["repoRoot"],
        repo_b
    );

    let hash_a = event_a["snapshotHash"].as_str().expect("hash A");
    let hash_b = event_b["snapshotHash"].as_str().expect("hash B");
    let row_a = wait_passed(&harness, &repo_a, hash_a).await;
    let row_b = wait_passed(&harness, &repo_b, hash_b).await;
    assert_eq!(row_a.recipe_id.as_deref(), Some("verify-a"));
    assert_eq!(row_b.recipe_id.as_deref(), Some("verify-b"));
}
