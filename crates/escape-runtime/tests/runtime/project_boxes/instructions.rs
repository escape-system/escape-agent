//! Skill index filtering/escaping and AGENTS.md instruction deltas.

use std::sync::Arc;

use serde_json::json;

use super::helpers::write_skill;
use crate::support::*;

#[tokio::test]
async fn skill_index_filters_and_escapes() {
    let harness = Harness::new_with_setup(
        vec![text_script("ok")],
        Arc::new(AllowAll),
        json!({"permission": {"skill": {"gamma": "deny"}}}),
        None,
        |work| {
            write_skill(
                work,
                "alpha",
                "Rust & <Build>",
                Some("Use & verify <carefully>"),
                None,
            );
            write_skill(
                work,
                "beta",
                "Beta Skill",
                Some("Manually invoked only"),
                Some(false),
            );
            write_skill(work, "gamma", "Gamma Skill", Some("Denied by config"), None);
            write_skill(work, "delta", "Delta Skill", None, None);
        },
    )
    .await;

    harness.prompt("hi").await;

    let system = &harness.model.requests()[0].system[1];
    assert!(system.contains("<available_skills>"), "got {system:?}");
    assert!(system.contains("id=\"alpha\""));
    assert!(system.contains("Rust &amp; &lt;Build&gt;"));
    assert!(system.contains("Use &amp; verify &lt;carefully&gt;"));
    assert!(!system.contains("id=\"beta\""));
    assert!(!system.contains("id=\"gamma\""));
    assert!(!system.contains("id=\"delta\""));
    assert!(!system.contains("Rust & <Build>"));
}

#[tokio::test]
async fn agents_file_change_publishes_a_delta_before_the_next_call() {
    let harness = Harness::new_with_setup(
        vec![text_script("first"), text_script("second")],
        Arc::new(AllowAll),
        json!({}),
        None,
        |work| {
            std::fs::write(work.join("AGENTS.md"), "First instruction marker.\n")
                .expect("agents file");
        },
    )
    .await;

    harness.prompt("first").await;
    assert!(harness.model.requests()[0].system[1].contains("First instruction marker."));
    assert_eq!(harness.sink.count("session.instructions.updated"), 0);

    std::fs::write(
        harness.work.join("AGENTS.md"),
        "Second instruction marker.\n",
    )
    .expect("agents update");
    harness.prompt("second").await;

    let kinds = harness.sink.kinds();
    let updated = kinds
        .iter()
        .position(|kind| kind == "session.instructions.updated")
        .expect("instructions delta");
    let last_step = kinds
        .iter()
        .rposition(|kind| kind == "session.step.started")
        .expect("step started");
    assert!(updated < last_step, "delta must precede the next request");

    let data = harness
        .sink
        .data("session.instructions.updated")
        .pop()
        .expect("delta data");
    let delta = data["delta"].as_object().expect("delta map");
    assert!(
        delta.keys().any(|key| key.starts_with("discovery:")),
        "changed source is reported: {delta:?}"
    );
    for (key, value) in delta {
        let value = value.as_str().expect("delta values are strings");
        assert!(
            value == "removed"
                || (value.len() == 16 && value.chars().all(|c| c.is_ascii_hexdigit())),
            "delta[{key}] is a hash or \"removed\", got {value:?}"
        );
    }
    assert!(
        data["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Second instruction marker.")
    );
    let envelope = harness
        .sink
        .events
        .lock()
        .expect("events")
        .iter()
        .find(|event| event.kind == "session.instructions.updated")
        .cloned()
        .expect("instruction envelope");
    let durable = envelope.durable.expect("instruction deltas are durable");
    assert!(durable.seq > 0, "durable events carry a sequence number");
    assert_eq!(durable.version, 2);
    let logged = harness
        .store
        .events_after(&harness.session, 0, 1_000)
        .await
        .expect("event log");
    let stored = logged
        .iter()
        .find(|event| event.kind == "session.instructions.updated")
        .expect("instructions delta persisted before publish");
    assert_eq!(stored.version, 2);
    assert_eq!(stored.seq, durable.seq);

    let requests = harness.model.requests();
    let second = &requests[1].system[1];
    assert!(second.contains("Second instruction marker."));
    assert!(!second.contains("First instruction marker."));
}
