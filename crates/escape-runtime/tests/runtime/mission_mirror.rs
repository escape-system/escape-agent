//! Mission-ledger mirroring for mutations, verifications, policy denials and
//! checkpoints (`docs/34` §5.1.1, §5.1.2, §5.1.3).

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

fn work_root(harness: &Harness) -> String {
    harness.work.to_string_lossy().into_owned()
}

#[tokio::test]
async fn mutation_and_verification_carry_mission_and_tool_call_ids() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_mission",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() { println!(\"mission\"); }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_verify_mission",
                json!({
                    "command": "cargo test --help >/dev/null",
                    "expectation": expectation(),
                }),
            ),
            text_script("Verified and done."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;
    harness.prompt("implement the mission").await;

    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("query")
        .expect("mission exists before tools");
    let root = work_root(&harness);
    let mutations = harness
        .store
        .list_mutations(&root, 10)
        .await
        .expect("mutations");
    assert_eq!(mutations.len(), 1);
    assert_eq!(mutations[0].mission_id, mission.id);
    assert_eq!(mutations[0].tool, "write");
    assert_eq!(mutations[0].tool_call_id, "call_write_mission");
    assert_eq!(mutations[0].actor_session_id, harness.session);
    assert_eq!(mutations[0].session_id, harness.session);
    assert_eq!(mutations[0].files, vec!["src/main.rs".to_owned()]);

    let verifications = harness
        .store
        .list_verifications(Some(&root), None, None, 10)
        .await
        .expect("verifications");
    assert_eq!(verifications.len(), 1);
    assert_eq!(verifications[0].status, "passed");
    assert_eq!(
        verifications[0].mission_id.as_deref(),
        Some(mission.id.as_str())
    );
    assert_eq!(verifications[0].snapshot_hash, mutations[0].snapshot_hash);

    let ledger = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    let kinds: Vec<&str> = ledger.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(kinds.first(), Some(&"mission.created"));
    for expected in [
        "mutation.recorded",
        "verification.recorded",
        "checkpoint.created",
    ] {
        assert!(kinds.contains(&expected), "missing {expected}: {kinds:?}");
    }
    for (index, event) in ledger.iter().enumerate() {
        assert_eq!(event.seq, i64::try_from(index + 1).unwrap());
    }
    let mutation_event = ledger
        .iter()
        .find(|event| event.kind == "mutation.recorded")
        .expect("mutation event");
    assert_eq!(mutation_event.data["toolCallID"], "call_write_mission");
    assert_eq!(mutation_event.data["actorSessionID"], harness.session);
    assert_eq!(
        mutation_event.session_id.as_deref(),
        Some(harness.session.as_str())
    );

    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("turn.settle checkpoint");
    assert_eq!(checkpoint.mission_id, mission.id);
    assert_eq!(checkpoint.trigger, "turn.settle");
    assert!(checkpoint.state.get("activeWaits").is_some());
    assert!(checkpoint.state.get("repos").is_some());
}

#[tokio::test]
async fn policy_denied_rows_and_events_resolve_the_active_mission() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_denied_read",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("Denied but continued."),
        ],
        Arc::new(DenyAll),
        json!({}),
        Some(json!([{"action": "read", "resource": "*", "effect": "ask"}])),
    )
    .await;
    harness.prompt("attempt a denied read").await;

    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("query")
        .expect("mission created before policy gate");
    let denials = harness
        .store
        .list_policy_denied(Some(&harness.session), Some(&mission.id), 10)
        .await
        .expect("policy denials");
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].mission_id.as_deref(), Some(mission.id.as_str()));
    assert_eq!(denials[0].tool_call_id.as_deref(), Some("call_denied_read"));
    assert_eq!(denials[0].reason_code, "user_denied");
    assert_eq!(denials[0].source, "user");

    let ledger = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    let kinds: Vec<&str> = ledger.iter().map(|event| event.kind.as_str()).collect();
    assert!(kinds.contains(&"policy.denied"), "{kinds:?}");
    assert!(kinds.contains(&"checkpoint.created"), "{kinds:?}");
    let denied_event = ledger
        .iter()
        .find(|event| event.kind == "policy.denied")
        .expect("denied event");
    assert_eq!(denied_event.data["reasonCode"], "user_denied");
    assert_eq!(denied_event.data["toolCallID"], "call_denied_read");
}
