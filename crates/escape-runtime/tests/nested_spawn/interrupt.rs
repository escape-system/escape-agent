//! Interrupt semantics across the session tree during foreground subagent
//! waits and before a background child starts.

use std::time::{Duration, Instant};

use escape_store::{Delivery, MessageQuery, NewInbox, Order};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn interrupt_during_foreground_subagent_wait_cancels_the_child() {
    let harness = Harness::new(
        vec![
            tool_script("call_root", "general", "SLOW_CHILD"),
            delayed_text_script("CHILD_DONE", Duration::from_secs(30)),
            text_script("ROOT_DONE"),
        ],
        nested_config(3),
    )
    .await;

    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "start", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let deadline = Instant::now() + Duration::from_secs(10);
    let child = loop {
        let children = harness
            .store
            .children(&harness.session)
            .await
            .expect("children");
        if let Some(child) = children.first() {
            break child.id.clone();
        }
        assert!(Instant::now() < deadline, "the root never spawned a child");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // Sync on the child's provider call, not just on the actor existing. A stop
    // that lands after the actor is registered but before it promotes the
    // queued prompt now withdraws that row (see `withdraw_queued_input`), so
    // the child would never run a turn and would legitimately have no idle row.
    // `requests` counts the root call first and the child call second.
    while harness.model.requests().len() < 2 {
        assert!(Instant::now() < deadline, "the child never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    harness
        .runtime
        .interrupt(&harness.session)
        .await
        .expect("interrupt the root");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("the root must settle");
    // Without the cancellation guard this waits the child's full 30s stream.
    harness
        .runtime
        .wait_idle(&child, Duration::from_secs(3))
        .await
        .expect("cancelling the parent must interrupt the child");

    let idle = harness
        .store
        .list_messages(MessageQuery {
            session_id: child.clone(),
            limit: 5,
            order: Order::Desc,
            cursor: None,
            kind: Some("idle".to_owned()),
        })
        .await
        .expect("child idle messages");
    assert_eq!(
        idle.items
            .first()
            .and_then(|message| message.get("outcome"))
            .and_then(Value::as_str),
        Some("interrupted")
    );

    let inbox = harness
        .store
        .list_inbox(&harness.session)
        .await
        .expect("inbox");
    assert!(
        !inbox
            .iter()
            .any(|item| item["payload"]["metadata"]["source"] == "subagent"),
        "a cancelled wait must not deliver a synthetic child result: {inbox:?}"
    );
}

/// A background spawn is "enqueue the child prompt, then notify the child".
/// When a stop lands in between, the queued prompt must be withdrawn with the
/// tree; before the withdrawal existed `interrupt` returned `false` here and
/// the child later ran the prompt anyway.
#[tokio::test]
async fn interrupt_before_a_background_child_starts_withdraws_its_prompt() {
    // Deterministic: queue a child prompt WITHOUT waking the child actor, then
    // interrupt the root. Withdrawing undelivered rows must prevent the child
    // from ever starting a turn.
    let harness = Harness::new(vec![], nested_config(3)).await;
    let child = background_child(&harness).await;

    let inbox_id = MessageId::new().into_inner();
    harness
        .store
        .enqueue(NewInbox {
            id: inbox_id.clone(),
            session_id: child.clone(),
            kind: "user".to_owned(),
            payload: json!({
                "text": "CHILD_WORK",
                "time": {"created": escape_types::now_millis()},
            }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("child prompt queued");

    // Prove the stop has something to withdraw before asserting it withdrew it.
    let queued = harness.store.list_inbox(&child).await.expect("child inbox");
    assert_eq!(queued.len(), 1, "the child prompt is queued: {queued:?}");
    assert_eq!(queued[0]["type"], "user");
    assert_eq!(queued[0]["id"], inbox_id.as_str());

    let interrupted = harness
        .runtime
        .interrupt(&harness.session)
        .await
        .expect("interrupt the root");
    assert!(
        interrupted,
        "withdrawing the child's queued prompt is a stop, even though neither actor is live"
    );

    let remaining = harness.store.list_inbox(&child).await.expect("child inbox");
    assert!(
        !remaining.iter().any(|item| item["type"] == "user"),
        "the child's undelivered prompt is withdrawn: {remaining:?}"
    );

    // `Harness` keeps its sink private, but `SessionExecutionStarted` is durable,
    // so the store's event log is the same evidence the sink would show.
    let events = harness
        .store
        .events_after(&child, 0, 200)
        .await
        .expect("child events");
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "session.execution.started"),
        "a withdrawn prompt never starts an execution: {:?}",
        events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>()
    );

    let node = harness
        .store
        .session_node(&child)
        .await
        .expect("child node")
        .expect("child exists");
    assert_eq!(node.status, "idle", "the child never became busy");

    assert!(
        harness.model.requests().is_empty(),
        "no provider call was made for the withdrawn prompt"
    );
    harness
        .runtime
        .wait_idle(&child, Duration::from_secs(2))
        .await
        .expect("the child has no queued work and no running execution");
}
