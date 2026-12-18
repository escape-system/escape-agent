//! Audit warning thresholds, deterministic order and manifest budgets.

use escape_runtime::audit::{AuditScope, SessionAuditOptions};
use escape_types::AuditThresholds;
use serde_json::json;

use crate::audit_support::*;

fn write_manifest(work: &std::path::Path, budgets: &serde_json::Value) {
    let dir = work.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    let manifest = json!({
        "version": 1,
        "budgets": budgets,
    });
    std::fs::write(dir.join("workspace.json"), manifest.to_string()).expect("manifest");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn audit_warnings_cover_all_codes_in_deterministic_order() {
    let (harness, root, child, _other) = new_harness_with_tree().await;
    let work = harness.work.to_string_lossy().into_owned();
    write_manifest(
        &harness.work,
        &json!({"diskMinFreeGb": 5, "ramMinFreeMb": 512, "targetDir": "target"}),
    );
    std::fs::create_dir_all(harness.work.join("src")).expect("src");
    std::fs::write(harness.work.join("src/lib.rs"), "pub fn x() {}\n").expect("file");
    for index in 0..3 {
        seed_policy(
            &harness.store,
            &format!("evt_pol_{index}"),
            &root,
            "live_path_protected",
            Some("write"),
            1_000 + i64::from(index),
        )
        .await;
    }
    harness
        .store
        .bump_nudge(&root, &work, "sha", "unverified:src/lib.rs", 3, 1_100)
        .await
        .expect("nudge");
    seed_mission(&harness.store, "mis_audit", &root, 900).await;
    seed_mission_event(
        &harness.store,
        "mis_audit",
        "evt_bg",
        "wait.background_requested",
        &root,
        1_200,
        json!({"sessionID": root, "detachedWaitIDs": [], "noop": true}),
    )
    .await;
    seed_repair(&harness.store, "rep_cancel", &root, "cancel_tool", 1_300).await;
    seed_job(
        &harness.store,
        "job_slow",
        &root,
        "succeeded",
        1_000,
        Some(120_000),
    )
    .await;
    append_event(
        &harness.store,
        "evt_mut",
        &root,
        "mutation.recorded",
        json!({
            "sessionID": root,
            "tool": "write",
            "action": "fs.write",
            "repoRoot": work,
            "snapshotHash": "sha",
            "files": ["src/lib.rs"]
        }),
        1_400,
    )
    .await;
    append_event(
        &harness.store,
        "evt_limit",
        &child,
        "session.execution.step_limit",
        json!({"sessionID": child, "steps": 10}),
        1_500,
    )
    .await;

    let options = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: None,
        thresholds: AuditThresholds::default(),
        generated: Some(7_000),
    };
    let probe = FakeProbe(LOW_RESOURCES);
    let report = harness
        .runtime
        .session_audit_report_with(&root, &options, &probe)
        .await
        .expect("report");
    assert_eq!(report.session_id, root);
    assert_eq!(report.scope, "tree");
    assert_eq!(report.generated, 7_000);
    assert_eq!(report.policy.denials, 3);
    assert_eq!(report.verify.loops, 1);
    assert_eq!(report.background.noop_requests, 1);
    assert_eq!(report.observer.cancellations, 1);
    assert_eq!(report.jobs.lock_wait_ms.max, 120_000);
    assert_eq!(report.usage.steps.limit_hits, 1);
    assert_eq!(report.verify.unverified.len(), 1);
    assert_eq!(report.resources.disk_free_bytes, Some(1_000_000));
    assert_eq!(report.resources.ram_available_bytes, Some(2_000_000));
    assert!(
        report
            .resources
            .active_target_dirs
            .as_ref()
            .is_some_and(|dirs| dirs.iter().any(|dir| dir == "target"))
    );
    let codes: Vec<&str> = report.warnings.iter().map(|w| w.code.as_str()).collect();
    assert_eq!(
        codes,
        vec![
            "verify_nudge_loop",
            "background_noop",
            "observer_cancellations",
            "policy_denial_pattern",
            "job_lock_wait",
            "resources_low",
            "resources_low",
            "unverified_changes",
            "step_limit_hits",
        ]
    );
    assert_eq!(report.warnings[0].count, Some(1));
    assert_eq!(report.warnings[3].count, Some(3));
    assert_eq!(report.warnings[5].severity.as_str(), "critical");
    assert!(report.warnings[5].message.contains("disk"));
    assert!(report.warnings[5].message.contains("5368709120"));
    assert!(report.warnings[6].message.contains("ram"));
    assert_eq!(report.warnings[7].count, Some(1));
    assert_eq!(report.warnings[8].count, Some(1));

    let again = harness
        .runtime
        .session_audit_report_with(&root, &options, &probe)
        .await
        .expect("report again");
    assert_eq!(again, report, "audit report is deterministic");

    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["sessionID"], root);
    assert_eq!(json["policy"]["byReason"]["live_path_protected"], 3);
    assert_eq!(
        json["policy"]["recent"][0]["alternative"]["tool"],
        json!("code_intel")
    );
    assert_eq!(
        json["verify"]["unverified"][0]["files"],
        json!(["src/lib.rs"])
    );
    assert_eq!(json["jobs"]["lockWaitMs"]["max"], 120_000);
    assert!(!json.to_string().contains("null"));
}

#[tokio::test]
async fn audit_threshold_overrides_and_tree_vs_session_scope() {
    let (harness, root, child, other) = new_harness_with_tree().await;
    for (id, session) in [
        ("evt_r1", root.as_str()),
        ("evt_r2", root.as_str()),
        ("evt_c1", child.as_str()),
        ("evt_c2", child.as_str()),
        ("evt_o1", other.as_str()),
    ] {
        seed_policy(&harness.store, id, session, "denied", Some("shell"), 1_000).await;
    }
    harness
        .store
        .bump_nudge(&root, "/repo", "sha", "blocker", 2, 1_000)
        .await
        .expect("nudge");
    seed_job(
        &harness.store,
        "job_wait",
        &root,
        "succeeded",
        1_000,
        Some(61_000),
    )
    .await;
    let probe = FakeProbe(UNKNOWN_RESOURCES);

    let tree_options = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: None,
        thresholds: AuditThresholds::default(),
        generated: Some(10),
    };
    let tree = harness
        .runtime
        .session_audit_report_with(&root, &tree_options, &probe)
        .await
        .expect("tree");
    assert_eq!(tree.policy.denials, 4);
    assert_eq!(tree.verify.loops, 0);
    let tree_codes: Vec<&str> = tree.warnings.iter().map(|w| w.code.as_str()).collect();
    assert_eq!(tree_codes, vec!["policy_denial_pattern", "job_lock_wait"]);

    let session_options = SessionAuditOptions {
        scope: AuditScope::Session,
        since: None,
        thresholds: AuditThresholds {
            verify_nudge_loop: 2,
            policy_denial_pattern: 2,
            job_lock_wait_ms: 100_000,
        },
        generated: Some(11),
    };
    let session = harness
        .runtime
        .session_audit_report_with(&root, &session_options, &probe)
        .await
        .expect("session");
    assert_eq!(session.scope, "session");
    assert_eq!(session.policy.denials, 2);
    assert_eq!(session.verify.loops, 1);
    assert_eq!(session.jobs.succeeded, 1);
    let session_codes: Vec<&str> = session.warnings.iter().map(|w| w.code.as_str()).collect();
    assert_eq!(
        session_codes,
        vec!["verify_nudge_loop", "policy_denial_pattern"]
    );
    assert!(session.resources.disk_free_bytes.is_none());
    assert!(session.resources.ram_available_bytes.is_none());
    let json = serde_json::to_value(&session).expect("json");
    assert!(json["resources"].get("diskFreeBytes").is_none());
    assert_eq!(json["verify"]["unverified"], json!([]));
    assert!(json.get("warnings").is_some());
    assert!(!json.to_string().contains("null"));

    let child_session = harness
        .runtime
        .session_audit_report_with(&child, &session_options, &probe)
        .await
        .expect("child session");
    assert_eq!(child_session.session_id, child);
    assert_eq!(child_session.policy.denials, 2);
    let child_tree_options = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: None,
        thresholds: AuditThresholds::default(),
        generated: Some(12),
    };
    let child_tree = harness
        .runtime
        .session_audit_report_with(&child, &child_tree_options, &probe)
        .await
        .expect("child tree");
    assert_eq!(child_tree.session_id, child);
    assert_eq!(child_tree.scope, "tree");
    assert_eq!(child_tree.policy.denials, 4);
}

#[tokio::test]
async fn audit_since_filters_sections_and_invalid_manifest_falls_back() {
    let (harness, root, child, _other) = new_harness_with_tree().await;
    let dir = harness.work.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), r#"{"version": 2}"#).expect("invalid manifest");
    seed_policy(
        &harness.store,
        "evt_old",
        &root,
        "denied",
        Some("write"),
        1_000,
    )
    .await;
    seed_policy(
        &harness.store,
        "evt_new",
        &root,
        "denied",
        Some("write"),
        2_000,
    )
    .await;
    seed_policy(
        &harness.store,
        "evt_child",
        &child,
        "denied",
        Some("write"),
        3_000,
    )
    .await;
    append_event(
        &harness.store,
        "evt_step_old",
        &root,
        "session.step.ended",
        json!({"sessionID": root, "tokens": {"input": 10, "output": 1}}),
        1_000,
    )
    .await;
    append_event(
        &harness.store,
        "evt_step_new",
        &root,
        "session.step.ended",
        json!({"sessionID": root, "tokens": {"input": 20, "output": 2}}),
        2_500,
    )
    .await;
    let options = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: Some(1_500),
        thresholds: AuditThresholds::default(),
        generated: Some(20),
    };
    // Invalid manifest falls back to default budgets, so low resources do not
    // trigger a warning and the report still answers.
    let probe = FakeProbe(LOW_RESOURCES);
    let report = harness
        .runtime
        .session_audit_report_with(&root, &options, &probe)
        .await
        .expect("report");
    assert_eq!(report.policy.denials, 2);
    assert_eq!(report.usage.steps.total, 1);
    assert_eq!(report.usage.tokens.input, 20);
    assert_eq!(report.resources.disk_free_bytes, Some(1_000_000));
    assert!(
        report
            .warnings
            .iter()
            .all(|warning| warning.code != "resources_low")
    );
    let no_since = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: None,
        thresholds: AuditThresholds::default(),
        generated: Some(21),
    };
    let full = harness
        .runtime
        .session_audit_report_with(&root, &no_since, &probe)
        .await
        .expect("full");
    assert_eq!(full.policy.denials, 3);
    assert_eq!(full.usage.steps.total, 2);
}
