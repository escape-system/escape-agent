//! Message transcript routes (`GET /api/session/{sid}/message` and `/{mid}`),
//! including the additive `?view=compact` projection for fast initial loads.

use axum::http::{Method, StatusCode};
use escape_store::NewMessage;
use serde_json::json;

use crate::waits_support::{WaitHarness, call};

async fn seed_compact_message(harness: &WaitHarness, big_patch: &str, inline_uri: &str) {
    harness
        .store
        .append_message(NewMessage {
            id: "msg_compact_1".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            time_created: 1_700_000_000_000,
            data: json!({
                "content": [
                    { "type": "text", "text": "Edited file." },
                    {
                        "type": "tool",
                        "id": "call_edit_1",
                        "name": "edit",
                        "state": {
                            "status": "completed",
                            "input": { "path": "src/lib.rs" },
                            "content": [
                                { "type": "file", "url": inline_uri, "mime": "image/png" },
                                { "type": "text", "text": format!("preview: {inline_uri}") }
                            ],
                            "metadata": {
                                "files": [
                                    {
                                        "file": "src/lib.rs",
                                        "status": "modified",
                                        "additions": 10,
                                        "deletions": 2,
                                        "patch": big_patch
                                    }
                                ]
                            }
                        }
                    }
                ]
            }),
        })
        .await
        .expect("append message");
}

#[tokio::test]
async fn list_messages_compact_omits_patches_and_inline_data_while_default_stays_full() {
    let harness = WaitHarness::new(vec![]).await;
    let session = harness.session.clone();
    let big_patch = "@@ -1,3 +1,3 @@\n-old\n+new\n".repeat(40);
    let inline_b64 = "A".repeat(400);
    let inline_uri = format!("data:image/png;base64,{inline_b64}");
    seed_compact_message(&harness, &big_patch, &inline_uri).await;

    // Default route keeps full wire shape with patch and inline data untouched.
    let (status, full) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{session}/message?limit=10"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let full = full.expect("full json body");
    let full_tool = &full["data"][0]["content"][1];
    assert_eq!(
        full_tool["state"]["metadata"]["files"][0]["patch"].as_str(),
        Some(big_patch.as_str())
    );
    assert!(full_tool["state"]["metadata"].get("patchOmitted").is_none());
    assert_eq!(
        full_tool["state"]["content"][0]["url"].as_str(),
        Some(inline_uri.as_str())
    );

    // Compact view strips heavy patch text and inline base64 data URIs while preserving counts.
    let (status, compact) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{session}/message?limit=10&view=compact"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let compact = compact.expect("compact json body");
    let compact_tool = &compact["data"][0]["content"][1];
    let file = &compact_tool["state"]["metadata"]["files"][0];
    assert_eq!(file["file"], "src/lib.rs");
    assert_eq!(file["status"], "modified");
    assert_eq!(file["additions"], 10);
    assert_eq!(file["deletions"], 2);
    assert_eq!(file["patch"], "");
    assert_eq!(compact_tool["state"]["metadata"]["patchOmitted"], true);
    let compact_url = compact_tool["state"]["content"][0]["url"].as_str().unwrap();
    assert!(
        compact_url.starts_with("[omitted image/png data:"),
        "{compact_url}"
    );
    let compact_text = compact_tool["state"]["content"][1]["text"]
        .as_str()
        .unwrap();
    assert!(
        compact_text.contains("[omitted image/png data:"),
        "{compact_text}"
    );
    assert!(!compact_text.contains(&inline_b64));

    // Single-message hydration endpoint always returns full patch text.
    let (status, single) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{session}/message/msg_compact_1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let single = single.expect("single json body");
    assert_eq!(
        single["data"]["content"][1]["state"]["metadata"]["files"][0]["patch"].as_str(),
        Some(big_patch.as_str())
    );

    // Invalid view fails cleanly with 400.
    let (status, _) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{session}/message?view=invalid"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // FTS5 search hits indexed assistant text while ignoring omitted patch blobs.
    let (status, found) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/message/search?q=Edited&limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let found = found.expect("search json body");
    assert_eq!(found["data"][0]["sessionId"], session);
    assert_eq!(found["data"][0]["messageId"], "msg_compact_1");
}

#[tokio::test]
async fn timeline_groups_consecutive_tool_and_reasoning_messages() {
    let harness = WaitHarness::new(vec![]).await;
    let session = harness.session.clone();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_t_u1".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            time_created: 1,
            data: json!({ "text": "Fix the bug" }),
        })
        .await
        .unwrap();
    for (id, name, patch) in [
        ("msg_t_a1", "read", ""),
        ("msg_t_a2", "edit", "@@ -1 +1 @@\n-a\n+b\n"),
    ] {
        harness
            .store
            .append_message(NewMessage {
                id: id.to_owned(),
                session_id: session.clone(),
                kind: "assistant".to_owned(),
                time_created: 2,
                data: json!({
                    "content": [{
                        "type": "tool",
                        "id": format!("call_{id}"),
                        "name": name,
                        "state": {
                            "status": "completed",
                            "metadata": {
                                "files": [{
                                    "file": "src/main.rs",
                                    "status": "modified",
                                    "additions": 1,
                                    "deletions": 1,
                                    "patch": patch
                                }]
                            }
                        }
                    }]
                }),
            })
            .await
            .unwrap();
    }
    harness
        .store
        .append_message(NewMessage {
            id: "msg_t_a3".to_owned(),
            session_id: session.clone(),
            kind: "assistant".to_owned(),
            time_created: 3,
            data: json!({ "content": [{ "type": "text", "text": "Done fixing the bug." }] }),
        })
        .await
        .unwrap();

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{session}/timeline?limit=20"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = body.expect("timeline json");
    let rows = body["data"].as_array().expect("timeline array");
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["kind"], "message");
    assert_eq!(rows[0]["id"], "msg_t_u1");
    assert_eq!(rows[1]["kind"], "group");
    assert_eq!(rows[1]["toolCount"], 2);
    assert_eq!(rows[1]["toolNames"], json!(["read", "edit"]));
    assert_eq!(rows[2]["kind"], "message");
    assert_eq!(rows[2]["id"], "msg_t_a3");
}
