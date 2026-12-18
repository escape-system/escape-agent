//! Mission ledger lifecycle: auto-create on turn start, epoch linking after
//! terminal/blocked missions, state-machine transitions, checkpoints and
//! dense event projections (`docs/34` §5.1.1, §5.1.3, §9.2).

use std::sync::Arc;

use escape_runtime::RuntimeError;
use escape_store::{MissionEventRow, StoreError};
use escape_types::MissionStatus;
use serde_json::json;

use crate::support::*;

async fn events(harness: &Harness, mission_id: &str) -> Vec<MissionEventRow> {
    harness
        .store
        .mission_events(mission_id, 0, 200)
        .await
        .expect("mission events")
}

fn assert_dense(events: &[MissionEventRow]) {
    for (index, event) in events.iter().enumerate() {
        assert_eq!(
            event.seq,
            i64::try_from(index + 1).expect("seq fits"),
            "mission_event seq must be dense: {:?}",
            events
                .iter()
                .map(|e| (e.seq, e.kind.as_str()))
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn auto_creates_active_mission_and_reuses_it() {
    let harness = Harness::new(
        vec![text_script("first"), text_script("second")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("build the mission feature").await;

    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("active mission query")
        .expect("active mission created on turn start");
    assert!(mission.id.starts_with("mis_"), "{}", mission.id);
    assert_eq!(mission.root_session_id, harness.session);
    assert_eq!(mission.parent_mission_id, None);
    assert_eq!(mission.status, "active");
    assert_eq!(mission.objective, "build the mission feature");
    assert!(mission.constraints.is_empty());
    assert_eq!(mission.capability_profile["version"], 1);
    let grants = mission.capability_profile["grants"]
        .as_array()
        .expect("grants array");
    assert_eq!(grants.len(), 9);
    for action in [
        "fs.read",
        "fs.search",
        "fs.write",
        "process.exec",
        "git.read",
        "verify",
        "delegate",
        "deploy",
        "network",
    ] {
        assert!(
            grants.iter().any(|grant| grant["action"] == action),
            "missing default grant {action}"
        );
    }
    assert!(mission.capability_profile.get("protectedPaths").is_none());
    assert_eq!(mission.budget["maxAutoExtensions"], 2);
    assert!(mission.created > 0 && mission.updated > 0);
    assert_eq!(mission.version, 1);

    let ledger = events(&harness, &mission.id).await;
    assert_dense(&ledger);
    assert_eq!(ledger[0].kind, "mission.created");
    assert_eq!(ledger[0].data["missionID"], mission.id);
    assert_eq!(ledger[0].data["rootSessionID"], harness.session);
    assert_eq!(ledger[0].data["status"], "active");
    assert!(ledger[0].data.get("parentMissionID").is_none());

    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("turn.settle checkpoint written for active mission");
    assert_eq!(checkpoint.mission_id, mission.id);
    assert_eq!(checkpoint.session_id, harness.session);
    assert_eq!(checkpoint.trigger, "turn.settle");
    assert_eq!(checkpoint.state["schemaVersion"], 1);
    assert_eq!(checkpoint.state["trigger"], "turn.settle");
    assert_eq!(checkpoint.state["constraints"], json!([]));
    assert_eq!(checkpoint.state["plan"], json!({"nodes": []}));
    assert_eq!(checkpoint.state["capabilityProfile"]["version"], 1);
    assert_eq!(checkpoint.state["budget"]["extensionsRemaining"], 2);
    assert_eq!(checkpoint.state["activeWaits"], json!([]));
    assert_eq!(checkpoint.state["repos"], json!([]));

    // The mirror of checkpoint.created lands in the same mission ledger.
    harness.prompt("second prompt reuses the mission").await;
    let ledger = events(&harness, &mission.id).await;
    assert_dense(&ledger);
    assert_eq!(
        ledger
            .iter()
            .filter(|event| event.kind == "mission.created")
            .count(),
        1,
        "mission.created is emitted once per epoch"
    );
    assert!(
        ledger
            .iter()
            .filter(|event| event.kind == "checkpoint.created")
            .count()
            >= 2,
        "turn.settle checkpoints mirror into mission_event"
    );
    let latest = harness
        .store
        .latest_mission(&harness.session)
        .await
        .expect("latest")
        .expect("exists");
    assert_eq!(latest.id, mission.id, "active mission reused");
}

#[tokio::test]
async fn terminal_and_blocked_missions_open_new_linked_epochs() {
    let harness = Harness::new(
        vec![text_script("one"), text_script("two"), text_script("three")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("epoch one").await;
    let first = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("query")
        .expect("first mission");
    let completed = harness
        .runtime
        .set_mission_status(&first.id, MissionStatus::Completed, Some("shipped"))
        .await
        .expect("complete");
    assert_eq!(completed.status, "completed");
    let status_checkpoint = harness
        .store
        .latest_checkpoint(&first.id)
        .await
        .expect("query")
        .expect("status checkpoint");
    assert_eq!(status_checkpoint.trigger, "status");
    assert_eq!(status_checkpoint.mission_id, first.id);
    // Terminal states are absorbing and non-transitions are rejected.
    let err = harness
        .runtime
        .set_mission_status(&first.id, MissionStatus::Active, None)
        .await
        .expect_err("terminal mission cannot reopen");
    assert!(matches!(err, RuntimeError::Store(StoreError::Invalid(_))));

    harness.prompt("epoch two after completion").await;
    let second = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("query")
        .expect("second mission");
    assert_ne!(second.id, first.id);
    assert_eq!(second.parent_mission_id.as_deref(), Some(first.id.as_str()));
    let frozen = harness
        .store
        .get_mission(&first.id)
        .await
        .expect("get")
        .expect("prior mission kept");
    assert_eq!(frozen.status, "completed");
    assert_eq!(frozen.objective, "epoch one");

    harness
        .runtime
        .set_mission_status(&second.id, MissionStatus::Blocked, Some("waiting"))
        .await
        .expect("block");
    harness.prompt("epoch three after block").await;
    let third = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("query")
        .expect("third mission");
    assert_ne!(third.id, second.id);
    assert_eq!(third.parent_mission_id.as_deref(), Some(second.id.as_str()));
    assert_eq!(
        harness
            .store
            .get_mission(&second.id)
            .await
            .expect("get")
            .expect("blocked kept")
            .status,
        "blocked"
    );
    let ledger = events(&harness, &third.id).await;
    assert_dense(&ledger);
    assert_eq!(ledger[0].data["parentMissionID"], second.id);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mission_state_machine_and_update_helpers_are_event_sourced() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("state machine"))
        .await
        .expect("ensure mission");
    assert_eq!(
        harness
            .runtime
            .ensure_active_mission(&harness.session, Some("ignored"))
            .await
            .expect("reuse")
            .id,
        mission.id
    );

    // active -> paused -> active -> blocked -> failed (terminal absorbing).
    let paused = harness
        .runtime
        .set_mission_status(&mission.id, MissionStatus::Paused, Some("pause"))
        .await
        .expect("pause");
    assert_eq!(paused.status, "paused");
    let err = harness
        .runtime
        .set_mission_status(&mission.id, MissionStatus::Blocked, None)
        .await
        .expect_err("paused cannot block directly");
    assert!(matches!(err, RuntimeError::Store(StoreError::Invalid(_))));
    harness
        .runtime
        .set_mission_status(&mission.id, MissionStatus::Active, Some("resume"))
        .await
        .expect("resume");
    harness
        .runtime
        .set_mission_status(&mission.id, MissionStatus::Blocked, Some("blocked"))
        .await
        .expect("block");
    let failed = harness
        .runtime
        .set_mission_status(&mission.id, MissionStatus::Failed, Some("boom"))
        .await
        .expect("fail");
    assert_eq!(failed.status, "failed");
    assert!(matches!(
        harness
            .runtime
            .set_mission_status(&mission.id, MissionStatus::Completed, None)
            .await
            .expect_err("failed absorbing"),
        RuntimeError::Store(StoreError::Invalid(_))
    ));

    // Goal / constraints / capability / budget / delegation helpers.
    let goal = harness
        .runtime
        .update_mission_goal(&mission.id, "updated objective")
        .await
        .expect("goal update");
    assert_eq!(goal.objective, "updated objective");
    let constraints = harness
        .runtime
        .update_mission_constraints(&mission.id, vec!["offline".to_owned()])
        .await
        .expect("constraints");
    assert_eq!(constraints.constraints, vec!["offline".to_owned()]);
    let profile = escape_types::CapabilityProfile {
        version: 1,
        grants: vec![escape_types::CapabilityGrant {
            action: "fs.read".to_owned(),
            paths: Some(vec!["crates/**".to_owned()]),
            commands: None,
        }],
        protected_paths: Some(vec![".env".to_owned()]),
    };
    let capability = harness
        .runtime
        .update_mission_capability(&mission.id, profile.clone())
        .await
        .expect("capability");
    assert_eq!(
        capability.capability_profile["protectedPaths"],
        json!([".env"])
    );
    let budget = harness
        .runtime
        .update_mission_budget(&mission.id, json!({"maxAutoExtensions": 4}))
        .await
        .expect("budget");
    assert_eq!(budget.budget["maxAutoExtensions"], 4);
    harness
        .runtime
        .delegate_capabilities(
            &mission.id,
            "ses_child_delegate",
            Some(&harness.session),
            vec![escape_types::CapabilityGrant {
                action: "verify".to_owned(),
                paths: None,
                commands: None,
            }],
        )
        .await
        .expect("delegate");

    let ledger = events(&harness, &mission.id).await;
    assert_dense(&ledger);
    let kinds: Vec<&str> = ledger.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(kinds[0], "mission.created");
    for expected in [
        "mission.status.changed",
        "mission.goal.updated",
        "mission.constraints.updated",
        "mission.capability.updated",
        "mission.budget.updated",
        "mission.capability.delegated",
    ] {
        assert!(kinds.contains(&expected), "missing {expected}: {kinds:?}");
    }
    let delegated = ledger
        .iter()
        .find(|event| event.kind == "mission.capability.delegated")
        .expect("delegated event");
    assert_eq!(delegated.data["sessionID"], "ses_child_delegate");
    assert_eq!(delegated.data["sourceSessionID"], harness.session);

    let updated_checkpoint = harness
        .runtime
        .mission_checkpoint(&harness.session, "status", None)
        .await
        .expect("checkpoint")
        .expect("mission exists");
    let checkpoint = harness
        .store
        .checkpoints_for_session(&harness.session, 80)
        .await
        .expect("checkpoint query")
        .into_iter()
        .find(|row| row.id == updated_checkpoint.id.as_str())
        .expect("checkpoint row");
    assert_eq!(checkpoint.trigger, "status");
    assert_eq!(checkpoint.state["constraints"], json!(["offline"]));
    assert_eq!(
        checkpoint.state["capabilityProfile"]["protectedPaths"],
        json!([".env"])
    );
    assert_eq!(checkpoint.state["budget"]["extensionsRemaining"], 4);
    assert_eq!(
        harness
            .store
            .get_mission(&mission.id)
            .await
            .expect("get")
            .expect("row")
            .version,
        9
    );
}
