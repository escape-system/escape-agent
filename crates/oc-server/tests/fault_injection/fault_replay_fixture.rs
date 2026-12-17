//! Scenario 8: anonymized incident replay fixture assertions and determinism.

use serde_json::Value;

use crate::replay_fold::{ROOT, fold_records, load_records};
use crate::replay_seed::replay_once;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn incident_fixture_replay_zero_capability_loss_and_deterministic() {
    let records = load_records();
    let metric = fold_records(&records);
    assert!(metric.policy_denials == 25, "{:?}", metric);
    assert_eq!(metric.denials_without_alternative, 0);
    assert!(
        metric.capability_loss.is_empty(),
        "{:?}",
        metric.capability_loss
    );
    assert_eq!(metric.effective_noop_detaches, 0, "{:?}", metric);
    assert!(
        metric.raw_noop_requests > 0,
        "incident shape keeps raw no-op requests"
    );
    assert_eq!(metric.deduped_background_requests, 2);
    assert_eq!(metric.progressed_cancelled, 0, "{:?}", metric);
    assert!(metric.progressing_observations >= 3);
    assert_eq!(metric.wrapped_verifications, 3);
    assert_eq!(metric.tool_inventories, 2);
    assert!(metric.verify_loops >= 1);

    // Anonymized ids only.
    for record in &records {
        for field in [
            "id",
            "sessionID",
            "parentID",
            "rootID",
            "targetID",
            "toolCallID",
            "waitID",
        ] {
            let Some(value) = record[field].as_str() else {
                continue;
            };
            assert!(
                value.starts_with("ses_fixture_")
                    || value.starts_with("msg_fixture_")
                    || value.starts_with("evt_fixture_")
                    || value.starts_with("ver_fixture_")
                    || value.starts_with("rep_fixture_")
                    || value.starts_with("wait_fixture_")
                    || value.starts_with("call_fixture_"),
                "non-anonymized id {field}={value}"
            );
        }
    }

    let base = tempfile::tempdir().expect("base");
    let (report, _) = replay_once(&records, base.path()).await;
    assert_eq!(report["sessionID"], ROOT);
    assert_eq!(report["scope"], "tree");
    assert_eq!(report["policy"]["denials"], 25);
    assert_eq!(report["policy"]["byReason"]["live_path_protected"], 10);
    assert_eq!(
        report["policy"]["byReason"]["capability_not_in_profile"],
        10
    );
    assert_eq!(
        report["policy"]["byReason"]["complex_side_effect_denied"],
        4
    );
    assert_eq!(report["policy"]["byReason"]["protected_artifact"], 1);
    let recent = report["policy"]["recent"].as_array().expect("recent");
    assert_eq!(recent.len(), 20);
    assert!(
        recent
            .iter()
            .all(|row| row["alternative"]["description"].is_string()),
        "policy recent rows must carry alternatives: {recent:?}"
    );
    assert_eq!(report["background"]["requests"], 5);
    assert_eq!(report["background"]["noopRequests"], 3);
    assert_eq!(report["background"]["detachedWaits"], 2);
    assert_eq!(report["background"]["foregroundWaits"], 1);
    assert_eq!(report["verify"]["nudges"], 5);
    assert_eq!(report["verify"]["loops"], 1);
    let verify_recent = report["verify"]["recent"]
        .as_array()
        .expect("verify recent");
    assert_eq!(verify_recent.len(), 3);
    assert!(verify_recent.iter().all(|row| row["status"] == "passed"));
    assert!(verify_recent.iter().any(|row| {
        row["command"]
            .as_str()
            .unwrap_or_default()
            .contains("flock")
    }));
    assert_eq!(report["observer"]["cancellations"], 2);
    assert_eq!(report["observer"]["repairs"]["notify"], 2);
    assert_eq!(report["observer"]["repairs"]["steer"], 1);
    assert_eq!(report["observer"]["repairs"]["checkpoint"], 1);
    assert_eq!(report["observer"]["repairs"]["cancelTool"], 2);

    let warnings = report["warnings"].as_array().expect("warnings");
    let warning_of = |code: &str| -> Vec<&Value> {
        warnings
            .iter()
            .filter(|warning| warning["code"] == code)
            .collect()
    };
    assert_eq!(warning_of("verify_nudge_loop")[0]["count"], 1);
    assert_eq!(warning_of("background_noop")[0]["count"], 3);
    assert_eq!(warning_of("observer_cancellations")[0]["count"], 2);
    let policy_warnings = warning_of("policy_denial_pattern");
    assert_eq!(policy_warnings.len(), 3, "{policy_warnings:?}");
    let mut policy_counts: Vec<u64> = policy_warnings
        .iter()
        .filter_map(|warning| warning["count"].as_u64())
        .collect();
    policy_counts.sort_unstable();
    assert_eq!(policy_counts, vec![4, 10, 10]);
    assert!(warning_of("unverified_changes").is_empty());

    // Repeated replay is deterministic (fresh temp store, fixed generated).
    let base2 = tempfile::tempdir().expect("base2");
    let (report2, metric2) = replay_once(&records, base2.path()).await;
    assert_eq!(report, report2, "audit replay must be deterministic");
    assert_eq!(metric.to_json(), metric2.to_json());
}
