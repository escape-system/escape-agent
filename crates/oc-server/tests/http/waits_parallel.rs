//! Parallel foreground waits and child-session-scoped detach over HTTP.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::waits_support::{WaitHarness, text_events, tool_events};

#[tokio::test]
async fn parallel_foreground_waits_all_detach_and_settle() {
    let harness = WaitHarness::new(vec![
        tool_events(&[
            (
                "call_a",
                "shell",
                json!({"command": "echo a", "lane": "waits-a", "timeout": 60_000}),
            ),
            (
                "call_b",
                "shell",
                json!({"command": "echo b", "lane": "waits-b", "timeout": 60_000}),
            ),
        ]),
        text_events("parent continued"),
    ])
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "start").await;
    let waits = harness.wait_for_waits(&sid, 2).await;
    let ids: Vec<String> = waits
        .iter()
        .map(|wait| wait["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(waits.iter().all(|wait| wait["status"] == "foreground"));
    assert!(waits.iter().all(|wait| wait["canBackground"] == true));
    assert_ne!(ids[0], ids[1]);
    harness.wait_for_running_tool_parts(2).await;

    assert_eq!(harness.background(&sid).await, 204);
    let detached = harness.waits(&sid).await;
    assert_eq!(detached.len(), 2);
    assert!(detached.iter().all(|wait| wait["status"] == "detached"));
    let detached_ids: Vec<String> = detached
        .iter()
        .map(|wait| wait["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(detached_ids, ids, "creation order is preserved");

    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.model.calls() < 2 {
        assert!(
            deadline > Instant::now(),
            "parallel detach blocked the turn"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    harness.runner.release();
    harness.runner.release();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if harness.waits(&sid).await.is_empty() {
            break;
        }
        assert!(deadline > Instant::now(), "parallel waits never settled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    harness.jobs.shutdown().await;
}

#[tokio::test]
async fn child_session_background_only_detaches_its_own_wait() {
    let harness = WaitHarness::new(vec![
        tool_events(&[(
            "call_root",
            "shell",
            json!({"command": "echo root", "lane": "waits-root", "timeout": 60_000}),
        )]),
        tool_events(&[(
            "call_child",
            "shell",
            json!({"command": "echo child", "lane": "waits-child", "timeout": 60_000}),
        )]),
        text_events("child continued"),
        text_events("root continued"),
    ])
    .await;
    let root = harness.session.clone();
    let child = harness.create_child("ses_waits_child_work").await;
    harness.prompt(&root, "root work").await;
    let root_waits = harness.wait_for_waits(&root, 1).await;
    let root_wait_id = root_waits[0]["id"].as_str().unwrap().to_owned();
    harness.prompt(&child, "child work").await;
    let child_waits = harness.wait_for_waits(&child, 1).await;
    let child_wait_id = child_waits[0]["id"].as_str().unwrap().to_owned();

    assert_eq!(harness.background(&child).await, 204);
    let child_after = harness.waits(&child).await;
    assert_eq!(child_after.len(), 1);
    assert_eq!(child_after[0]["id"], child_wait_id);
    assert_eq!(child_after[0]["status"], "detached");
    let root_after = harness.waits(&root).await;
    assert_eq!(root_after.len(), 1, "child POST must not detach parent");
    assert_eq!(root_after[0]["id"], root_wait_id);
    assert_eq!(root_after[0]["status"], "foreground");

    assert_eq!(harness.background(&root).await, 204);
    assert_eq!(harness.waits(&root).await[0]["status"], "detached");
    let child_part = harness
        .messages(&child)
        .await
        .into_iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
        .flatten()
        .find(|part| {
            part.pointer("/state/metadata/waitID")
                .and_then(Value::as_str)
                == Some(child_wait_id.as_str())
        })
        .expect("child tool part");
    assert_eq!(
        child_part.pointer("/state/status").and_then(Value::as_str),
        Some("completed")
    );

    harness.runner.release();
    harness.runner.release();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if harness.waits(&root).await.is_empty() && harness.waits(&child).await.is_empty() {
            break;
        }
        assert!(deadline > Instant::now(), "child/root waits never settled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    harness.jobs.shutdown().await;
}
