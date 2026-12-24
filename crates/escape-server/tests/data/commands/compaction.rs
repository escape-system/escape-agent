use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{call, create_session, harness, session_id};

#[tokio::test]
async fn compress_command_and_prompt_alias_admit_compaction() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap();
    let compress = commands["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "compress")
        .expect("builtin compress command")
        .clone();
    assert_eq!(
        compress["description"],
        "Compress the session to reduce context size"
    );
    assert!(compress.get("template").is_none());

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/command"),
        Some(json!({"name": "compress"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());

    // The row `/compress` admitted; the later admission must return its id.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({"text": "/compress"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert_eq!(body["data"]["type"], "compaction");
    // Coalescing: the builtin `/compress` above already queued a compaction, so
    // this admission returns that same row instead of minting a second one.
    assert_eq!(
        body["data"]["coalesced"], true,
        "the second admission must coalesce: {body:?}"
    );
    let prompt_id = body["data"]["id"].as_str().expect("prompt id").to_owned();

    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/inbox"),
        None,
    )
    .await;
    let inbox = body.unwrap();
    let pending: Vec<&serde_json::Value> = inbox["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "compaction")
        .collect();
    assert_eq!(
        pending.len(),
        1,
        "exactly one pending compaction row after two admissions: {inbox:?}"
    );
    // Same identity, not a fresh row with a coincidentally equal type: the
    // client's queued badge is keyed by this id.
    assert_eq!(
        pending[0]["id"], prompt_id,
        "the coalesced admission returns the pending row's id: {inbox:?}"
    );

    let (_, body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/message?order=asc"),
        None,
    )
    .await;
    let messages = body.unwrap();
    assert!(
        messages["data"].as_array().unwrap().iter().all(|message| {
            message["text"].as_str() != Some("/compress")
                && message["content"].as_array().is_none_or(|parts| {
                    parts
                        .iter()
                        .all(|part| part["text"].as_str() != Some("/compress"))
                })
        }),
        "the raw /compress alias must not be persisted as a user prompt: {messages:?}"
    );
}

/// Coalescing is identity-preserving and silent: while a `compaction` row is
/// pending, a second admission returns that same id and publishes no second
/// `session.inbox.enqueued`.
#[tokio::test]
async fn compaction_admissions_coalesce_onto_the_pending_row() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/compact"),
        Some(json!({"id": "msg_compact_1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let first = body.unwrap();
    assert_eq!(first["data"]["id"], "msg_compact_1");
    assert_eq!(first["data"]["coalesced"], false, "the first admits");

    // A caller-supplied id on the second admission is moot: the pending row
    // already owns the identity the queued badge is keyed by.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/compact"),
        Some(json!({"id": "msg_compact_2"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let second = body.unwrap();
    assert_eq!(
        second["data"]["id"], first["data"]["id"],
        "the coalesced admission returns the pending row's id: {second:?}"
    );
    assert_eq!(second["data"]["coalesced"], true, "{second:?}");

    let store = harness.state.store().expect("store");
    let inbox = store.list_inbox(&sid).await.expect("inbox");
    assert_eq!(
        inbox
            .iter()
            .filter(|item| item["type"] == "compaction")
            .count(),
        1,
        "no second row: {inbox:?}"
    );

    // Read the durable log, not the sink: it proves the coalesced admission
    // published no duplicate doorbell for a row that already exists.
    let enqueued = store
        .events_after(&sid, 0, 1_000)
        .await
        .expect("event log")
        .into_iter()
        .filter(|event| event.kind == "session.inbox.enqueued")
        .count();
    assert_eq!(
        enqueued, 1,
        "coalescing must not publish a second session.inbox.enqueued"
    );
}

/// Coalescing `POST /compact` with `delivery: "steer"` onto an already-pending
/// `queue` compaction row must upgrade its delivery in place without minting a
/// duplicate inbox item or a second `session.inbox.enqueued` event.
#[tokio::test]
async fn post_compact_coalescing_upgrades_queued_compaction_to_steer() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/compact"),
        Some(json!({"id": "msg_cmp_queue", "delivery": "queue"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let first = body.unwrap();
    assert_eq!(first["data"]["delivery"], "queue");
    assert_eq!(first["data"]["coalesced"], false);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/compact"),
        Some(json!({"id": "msg_cmp_steer", "delivery": "steer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let second = body.unwrap();
    assert_eq!(second["data"]["id"], "msg_cmp_queue");
    assert_eq!(second["data"]["coalesced"], true);
    assert_eq!(
        second["data"]["delivery"], "steer",
        "coalescing a steered compaction must upgrade the pending row: {second:?}"
    );

    let store = harness.state.store().expect("store");
    let inbox = store.list_inbox(&sid).await.expect("inbox");
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    assert_eq!(inbox[0]["delivery"], "steer", "{inbox:?}");

    let events = store.events_after(&sid, 0, 1_000).await.expect("event log");
    let enqueued = events
        .iter()
        .filter(|event| event.kind == "session.inbox.enqueued")
        .count();
    assert_eq!(
        enqueued, 1,
        "upgrading delivery must not duplicate session.inbox.enqueued"
    );
    let delivery_changed: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "session.inbox.delivery.changed")
        .collect();
    assert_eq!(
        delivery_changed.len(),
        1,
        "upgrading delivery must emit durable session.inbox.delivery.changed: {events:?}"
    );
    assert_eq!(delivery_changed[0].data["inboxID"], "msg_cmp_queue");
    assert_eq!(delivery_changed[0].data["delivery"], "steer");
}

/// `/compact`, `/compaction`, and `/compress` resolve through one unified graded
/// pipeline across `/prompt`, `/command`, and `/compact`, merging grade/note
/// updates cleanly when coalescing onto a pending row and rejecting invalid grades.
#[tokio::test]
async fn unified_compaction_aliases_and_graded_levels() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    // Invalid grade on POST /compact fails with 400 BadRequestError.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/compact"),
        Some(json!({"level": 9})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "BadRequestError");

    // `/compaction 3 preserve schema` via /prompt admits level=deep + note.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({"text": "/compaction 3 preserve schema"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let first = body.unwrap();
    assert_eq!(first["data"]["type"], "compaction");
    assert_eq!(first["data"]["payload"]["level"], "deep");
    assert_eq!(first["data"]["payload"]["note"], "preserve schema");

    // `/compact full` coalesces and upgrades grade to level=full while preserving existing note.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({"text": "/compact full", "delivery": "steer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let second = body.unwrap();
    assert_eq!(second["data"]["coalesced"], true);
    assert_eq!(second["data"]["delivery"], "steer");
    assert_eq!(second["data"]["payload"]["level"], "full");
    assert_eq!(second["data"]["payload"]["note"], "preserve schema");

    // `POST /command` accepts `compaction` / `compact` / `compress` with level arguments.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/command"),
        Some(json!({"name": "compaction", "text": "light recent focus"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let store = harness.state.store().expect("store");
    let inbox = store.list_inbox(&sid).await.expect("inbox");
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    assert_eq!(inbox[0]["payload"]["level"], "light");
    assert_eq!(inbox[0]["payload"]["note"], "recent focus");

    // Never persisted any slash alias as a user prompt message.
    let (_, msg_body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/message?order=asc"),
        None,
    )
    .await;
    let items = msg_body.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        items.is_empty(),
        "compaction slash commands must not materialize user rows: {items:?}"
    );
}
