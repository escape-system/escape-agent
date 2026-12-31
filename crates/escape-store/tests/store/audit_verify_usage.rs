use escape_store::{NewEvent, NewSession, NewSessionTree, Store};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(super) async fn create_tree(store: &Store) {
    for (id, parent, root, depth, role, metadata) in [
        ("ses_root", None, "ses_root", 0, "primary", None),
        (
            "ses_child",
            Some("ses_root"),
            "ses_root",
            1,
            "subagent",
            None,
        ),
        (
            "ses_peer",
            None,
            "ses_root",
            0,
            "coordinator",
            Some(json!({"peerID": "ses_root"})),
        ),
        ("ses_other", None, "ses_other", 0, "primary", None),
    ] {
        store
            .create_session_with_tree(
                NewSession {
                    id: id.to_owned(),
                    parent_id: parent.map(str::to_owned),
                    project_id: "prj_audit".to_owned(),
                    directory: "/tmp/audit".to_owned(),
                    title: Some(id.to_owned()),
                    agent: Some("engineer".to_owned()),
                    model: None,
                    metadata,
                    permissions: None,
                    time_created: 1,
                },
                NewSessionTree {
                    root_id: root.to_owned(),
                    depth,
                    role: role.to_owned(),
                    spawn_allowed: true,
                },
            )
            .await
            .expect("session");
    }
}

async fn append(
    store: &Store,
    id: &str,
    session: &str,
    kind: &str,
    data: serde_json::Value,
    created: i64,
) {
    store
        .append_event(NewEvent {
            id: id.to_owned(),
            aggregate_id: session.to_owned(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("event");
}

fn hash_files(repo: &std::path::Path, files: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        let digest = std::fs::read(repo.join(file)).map_or_else(
            |_| "missing".to_owned(),
            |bytes| escape_types::hex::encode(Sha256::digest(&bytes)),
        );
        hasher.update(file.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    escape_types::hex::encode(hasher.finalize())
}

fn verification_event(
    status: &str,
    repo_root: &str,
    snapshot: &str,
    created: i64,
) -> serde_json::Value {
    let mut value = json!({
        "sessionID": "ses_root",
        "id": format!("ver_{status}_{created}"),
        "repoRoot": repo_root,
        "snapshotHash": snapshot,
        "scope": "root",
        "command": "cargo test",
        "source": "shell",
        "status": status,
    });
    if status == "passed" {
        value["exitCode"] = json!(0);
    } else {
        value["exitCode"] = json!(101);
        value["failureSignature"] = json!("sig");
        value["durationMs"] = json!(1500);
    }
    value
}

#[tokio::test]
async fn audit_verify_nudges_recent_unverified_and_failed_verifications() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    let repo = tempfile::tempdir().expect("repo");
    std::fs::create_dir_all(repo.path().join("src")).expect("src");
    std::fs::write(repo.path().join("src/main.rs"), "fn main() {}\n").expect("file");
    let repo_root = repo.path().to_string_lossy().into_owned();
    let hash = hash_files(repo.path(), &["src/main.rs"]);

    store
        .bump_nudge(
            "ses_root",
            &repo_root,
            &hash,
            "unverified:src/main.rs",
            2,
            1_000,
        )
        .await
        .expect("nudge 2");
    store
        .bump_nudge("ses_child", &repo_root, &hash, "failed:sig", 3, 1_500)
        .await
        .expect("nudge 3");

    append(
        &store,
        "evt_mut",
        "ses_root",
        "mutation.recorded",
        json!({
            "sessionID": "ses_root",
            "tool": "write",
            "action": "fs.write",
            "repoRoot": repo_root,
            "snapshotHash": hash,
            "files": ["src/main.rs"]
        }),
        2_000,
    )
    .await;
    append(
        &store,
        "evt_fail",
        "ses_root",
        "verification.recorded",
        verification_event("failed", &repo_root, &hash, 2_100),
        2_100,
    )
    .await;

    let tree_ids = vec![
        "ses_root".to_owned(),
        "ses_child".to_owned(),
        "ses_peer".to_owned(),
    ];
    let tree = store
        .audit_verify(&tree_ids, None, 3)
        .await
        .expect("verify");
    assert_eq!(tree.nudges, 2);
    assert_eq!(tree.loops, 1);
    assert_eq!(tree.recent.len(), 1);
    assert_eq!(tree.recent[0].status, "failed");
    assert_eq!(tree.recent[0].duration_ms, Some(1500));
    assert_eq!(tree.unverified.len(), 1);
    let unverified = &tree.unverified[0];
    assert_eq!(unverified.repo_root, repo_root);
    assert_eq!(unverified.snapshot_hash, hash);
    assert_eq!(unverified.files, vec!["src/main.rs".to_owned()]);
    assert_eq!(
        unverified.failed_verifications.as_ref().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        unverified.failed_verifications.as_ref().expect("failed")[0].exit_code,
        Some(101)
    );

    let threshold_two = store
        .audit_verify(&tree_ids, None, 2)
        .await
        .expect("threshold");
    assert_eq!(threshold_two.loops, 2);
    let since = store
        .audit_verify(&tree_ids, Some(1_500), 3)
        .await
        .expect("since");
    assert_eq!(since.unverified.len(), 1);
    assert_eq!(since.recent.len(), 1);

    append(
        &store,
        "evt_pass",
        "ses_root",
        "verification.recorded",
        verification_event("passed", &repo_root, &hash, 2_500),
        2_500,
    )
    .await;
    let verified = store
        .audit_verify(&tree_ids, None, 3)
        .await
        .expect("verified");
    assert!(verified.unverified.is_empty(), "{:?}", verified.unverified);
    assert_eq!(verified.recent.len(), 2);
    let child_only = store
        .audit_verify(&["ses_child".to_owned()], None, 3)
        .await
        .expect("child");
    assert_eq!(child_only.nudges, 1);
    assert!(child_only.unverified.is_empty());
}

/// Verification recording hashes the repository's whole mutation ledger (every
/// session), not just the scoped session's files: a passing verification
/// recorded for one tree must match even when another session mutated a
/// different file in the same repository.
#[tokio::test]
async fn audit_verify_matches_the_repo_wide_ledger_snapshot_hash() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    let repo = tempfile::tempdir().expect("repo");
    std::fs::create_dir_all(repo.path().join("src")).expect("src");
    std::fs::write(repo.path().join("src/a.rs"), "fn a() {}\n").expect("a");
    std::fs::write(repo.path().join("src/b.rs"), "fn b() {}\n").expect("b");
    let repo_root = repo.path().to_string_lossy().into_owned();

    append(
        &store,
        "evt_mut_a",
        "ses_root",
        "mutation.recorded",
        json!({
            "sessionID": "ses_root",
            "tool": "write",
            "action": "fs.write",
            "repoRoot": repo_root,
            "snapshotHash": "ignored",
            "files": ["src/a.rs"]
        }),
        2_000,
    )
    .await;
    // A different session mutated another file of the same repository.
    append(
        &store,
        "evt_mut_b",
        "ses_other",
        "mutation.recorded",
        json!({
            "sessionID": "ses_other",
            "tool": "write",
            "action": "fs.write",
            "repoRoot": repo_root,
            "snapshotHash": "ignored",
            "files": ["src/b.rs"]
        }),
        2_100,
    )
    .await;

    // The verification snapshot hash covers the whole ledger (a.rs + b.rs).
    let repo_hash = hash_files(repo.path(), &["src/a.rs", "src/b.rs"]);
    append(
        &store,
        "evt_pass",
        "ses_root",
        "verification.recorded",
        verification_event("passed", &repo_root, &repo_hash, 2_200),
        2_200,
    )
    .await;

    let tree_ids = vec![
        "ses_root".to_owned(),
        "ses_child".to_owned(),
        "ses_peer".to_owned(),
    ];
    let report = store
        .audit_verify(&tree_ids, None, 3)
        .await
        .expect("verify");
    assert!(
        report.unverified.is_empty(),
        "the passing repo-wide verification covers the tree: {:?}",
        report.unverified
    );
    assert_eq!(report.recent.len(), 1);
    assert_eq!(report.recent[0].status, "passed");
}

#[tokio::test]
async fn audit_usage_aggregates_steps_tokens_extensions_limits_and_compactions() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    for (id, session, input, output, created) in [
        ("evt_s1", "ses_root", 100, 10, 1_000),
        ("evt_s2", "ses_root", 200, 20, 1_100),
        ("evt_s3", "ses_child", 300, 30, 1_200),
        ("evt_s4", "ses_other", 400, 40, 1_300),
    ] {
        append(
            &store,
            id,
            session,
            "session.step.ended",
            json!({
                "sessionID": session,
                "tokens": {"input": input, "output": output, "reasoning": 0, "cache": {"read": 0, "write": 0}}
            }),
            created,
        )
        .await;
    }
    append(
        &store,
        "evt_ext",
        "ses_root",
        "session.execution.mission_step_extended",
        json!({"sessionID":"ses_root","steps":5}),
        1_400,
    )
    .await;
    append(
        &store,
        "evt_lim",
        "ses_child",
        "session.execution.step_limit",
        json!({"sessionID":"ses_child","steps":10}),
        1_500,
    )
    .await;
    append(
        &store,
        "evt_cmp",
        "ses_root",
        "session.compaction.ended",
        json!({"sessionID":"ses_root","reason":"auto","text":"x"}),
        1_600,
    )
    .await;
    append(
        &store,
        "evt_cmp2",
        "ses_other",
        "session.compaction.ended",
        json!({"sessionID":"ses_other","reason":"auto","text":"x"}),
        1_650,
    )
    .await;

    let tree_ids = vec![
        "ses_root".to_owned(),
        "ses_child".to_owned(),
        "ses_peer".to_owned(),
    ];
    let usage = store.audit_usage(&tree_ids, None).await.expect("usage");
    assert_eq!(usage.steps.total, 3);
    assert_eq!(usage.steps.per_session.get("ses_root"), Some(&2));
    assert_eq!(usage.steps.per_session.get("ses_child"), Some(&1));
    assert_eq!(usage.steps.extensions, 1);
    assert_eq!(usage.steps.limit_hits, 1);
    assert_eq!(usage.tokens.input, 600);
    assert_eq!(usage.tokens.output, 60);
    assert_eq!(
        usage.tokens.by_session.get("ses_root").expect("root").input,
        300
    );
    assert_eq!(
        usage
            .tokens
            .by_session
            .get("ses_child")
            .expect("child")
            .output,
        30
    );
    assert_eq!(usage.context.compactions, 1);
    assert_eq!(usage.context.peak_tokens, 330);

    let since = store
        .audit_usage(&tree_ids, Some(1_200))
        .await
        .expect("since");
    assert_eq!(since.steps.total, 1);
    assert_eq!(since.tokens.input, 300);
    assert_eq!(since.context.peak_tokens, 330);
    assert_eq!(since.steps.extensions, 1);
    assert_eq!(since.steps.limit_hits, 1);
    assert_eq!(since.context.compactions, 1);

    let session = store
        .audit_usage(&["ses_root".to_owned()], None)
        .await
        .expect("session");
    assert_eq!(session.steps.total, 2);
    assert_eq!(session.tokens.input, 300);
    assert_eq!(session.context.peak_tokens, 220);
}

#[tokio::test]
async fn audit_verify_recent_rows_are_bounded_to_twenty() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    for index in 0..25_i64 {
        append(
            &store,
            &format!("evt_many_{index:02}"),
            "ses_root",
            "verification.recorded",
            json!({
                "sessionID": "ses_root",
                "id": format!("ver_many_{index:02}"),
                "repoRoot": "/repo",
                "snapshotHash": format!("sha_{index:02}"),
                "scope": "root",
                "command": format!("cargo test {index}"),
                "source": "shell",
                "status": "passed",
                "exitCode": 0
            }),
            1_000 + index,
        )
        .await;
    }
    let audit = store
        .audit_verify(&["ses_root".to_owned()], None, 3)
        .await
        .expect("verify");
    assert_eq!(audit.recent.len(), 20);
    assert_eq!(audit.recent[0].id.as_deref(), Some("ver_many_24"));
    assert_eq!(audit.recent[19].id.as_deref(), Some("ver_many_05"));
}
