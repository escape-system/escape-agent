//! Frozen communication rules: sibling `allow_peers` grants and foreman
//! direct/topic gating.

use std::sync::Arc;

use escape_runtime::JobTools;
use serde_json::json;

use super::harness_helpers::{denial_alternative, denial_reason, enable_l4};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sibling_peer_messaging_grants_and_foreman_topic_gating() {
    let harness = Harness::new(
        vec![
            text_script("organizer ready"),
            text_script("foreman ready"),
            text_script("worker b ready"),
            text_script("worker a ready"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");
    let write = subagent_tool(&harness, "session_write");
    let root_ctx = tool_context(&harness, &harness.session);
    let org_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let org_ctx = tool_context(&harness, &org_id);
    let foreman_id = spawn
        .execute(
            &org_ctx,
            json!({"agent": "foreman", "description": "belt", "prompt": "go", "background": false}),
        )
        .await
        .expect("foreman")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let worker_b = spawn
        .execute(
            &org_ctx,
            json!({"agent": "general", "description": "b", "prompt": "go", "background": false}),
        )
        .await
        .expect("worker b")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let worker_a = spawn
        .execute(
            &org_ctx,
            json!({
                "agent": "general",
                "description": "a",
                "prompt": "go",
                "background": false,
                "allow_peers": [worker_b]
            }),
        )
        .await
        .expect("worker a with allow_peers")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let stored_a = harness
        .store
        .get_session(&worker_a)
        .await
        .expect("session")
        .expect("present");
    assert_eq!(
        stored_a["metadata"]["subagent"]["allowPeers"],
        json!([worker_b])
    );

    // Worker-issued grants and invalid grant targets are rejected.
    let b_ctx = tool_context(&harness, &worker_b);
    let unauthorized = spawn
        .execute(
            &b_ctx,
            json!({"agent": "general", "description": "child", "prompt": "no", "background": true, "allow_peers": ["*"]}),
        )
        .await
        .expect_err("workers may not grant allow_peers");
    assert_eq!(denial_reason(&unauthorized), "peer_messaging_denied");
    for bad in ["nope", "ses_missing", "agent:ghost"] {
        let err = spawn
            .execute(
                &org_ctx,
                json!({"agent": "general", "description": "bad", "prompt": "no", "background": true, "allow_peers": [bad]}),
            )
            .await
            .expect_err("invalid allow_peers target rejected");
        assert!(
            err.message.contains("InvalidToolInput"),
            "{bad}: {}",
            err.message
        );
    }

    // Default-deny sibling talk; explicit grant allows it; worker -> own organizer works.
    let denied = talk
        .execute(
            &b_ctx,
            json!({"to": worker_a, "kind": "note", "text": "hi"}),
        )
        .await
        .expect_err("ungranted sibling talk denied");
    assert_eq!(denial_reason(&denied), "peer_messaging_denied");
    assert!(
        denied.message.contains("SiblingScopeError")
            && denied.message.contains("reason_code=peer_messaging_denied")
            && denial_alternative(&denied).contains("allow_peers")
            && denial_alternative(&denied).contains(&worker_a),
        "{} / {}",
        denied.message,
        denial_alternative(&denied)
    );
    talk.execute(
        &tool_context(&harness, &worker_a),
        json!({"to": worker_b, "kind": "note", "text": "granted"}),
    )
    .await
    .expect("explicit allow_peers grant permits sibling talk");
    assert_eq!(
        harness
            .store
            .list_inbox(&worker_b)
            .await
            .expect("inbox")
            .len(),
        1
    );
    talk.execute(
        &b_ctx,
        json!({"kind": "note", "text": "progress to own organizer"}),
    )
    .await
    .expect("worker reports to own organizer");
    assert_eq!(
        harness
            .store
            .list_inbox(&org_id)
            .await
            .expect("inbox")
            .len(),
        1
    );

    // Non-organizer workers cannot message foreman directly (talk/write/notify).
    for (tool, name, input) in [
        (
            &talk,
            "talk",
            json!({"to": foreman_id, "kind": "note", "text": "hi"}),
        ),
        (
            &write,
            "session_write",
            json!({"session_id": foreman_id, "text": "hi"}),
        ),
    ] {
        let err = tool
            .execute(&b_ctx, input)
            .await
            .expect_err("worker direct foreman denied");
        assert_eq!(denial_reason(&err), "foreman_direct_denied", "{name}");
        assert!(
            err.message.contains("foreman_direct_denied")
                && denial_alternative(&err).contains("organizer")
                && denial_alternative(&err).contains("foreman"),
            "{name}: {} / {}",
            err.message,
            denial_alternative(&err)
        );
    }
    let job = JobTools::new(harness.runtime.clone())
        .registry()
        .get("job")
        .cloned()
        .expect("job");
    let worker_notify = job
        .execute(
            &b_ctx,
            json!({"action": "notify", "session_id": foreman_id, "text": "bypass"}),
        )
        .await
        .expect_err("worker job notify to foreman denied");
    assert_eq!(denial_reason(&worker_notify), "foreman_direct_denied");

    // Organizer <-> foreman requires a structured conveyor topic on talk/write;
    // job notify is conveyor work and always allowed.
    for topic in [None, Some("chat")] {
        let mut input = json!({"to": foreman_id, "kind": "note", "text": "build it"});
        if let Some(topic) = topic {
            input["topic"] = json!(topic);
        }
        let err = talk
            .execute(&org_ctx, input)
            .await
            .expect_err("organizer->foreman topic required");
        assert_eq!(denial_reason(&err), "conveyor_topic_required");
        assert!(
            err.message.contains("conveyor_topic_required")
                && denial_alternative(&err).contains("build"),
            "{}",
            err.message
        );
    }
    talk.execute(
        &org_ctx,
        json!({"to": foreman_id, "kind": "note", "text": "build it", "topic": "build"}),
    )
    .await
    .expect("organizer->foreman talk with topic");
    let err = write
        .execute(
            &org_ctx,
            json!({"session_id": foreman_id, "text": "verify it"}),
        )
        .await
        .expect_err("organizer->foreman session_write topic required");
    assert_eq!(denial_reason(&err), "conveyor_topic_required");
    write
        .execute(
            &org_ctx,
            json!({"session_id": foreman_id, "text": "verify it", "topic": "verification"}),
        )
        .await
        .expect("organizer->foreman write with topic");
    let foreman_ctx = tool_context(&harness, &foreman_id);
    let err = talk
        .execute(
            &foreman_ctx,
            json!({"to": org_id, "kind": "note", "text": "done"}),
        )
        .await
        .expect_err("foreman->organizer topic required");
    assert_eq!(denial_reason(&err), "conveyor_topic_required");
    talk.execute(
        &foreman_ctx,
        json!({"to": org_id, "kind": "note", "text": "done", "topic": "conveyor"}),
    )
    .await
    .expect("foreman->organizer talk with topic");
    job.execute(
        &org_ctx,
        json!({"action": "notify", "session_id": foreman_id, "text": "belt update"}),
    )
    .await
    .expect("organizer job notify to foreman is conveyor work");
    talk.execute(
        &root_ctx,
        json!({"to": foreman_id, "kind": "note", "text": "root note"}),
    )
    .await
    .expect("root may message foreman without topic");

    // Topical messaging to workers still needs no topic.
    talk.execute(
        &org_ctx,
        json!({"to": worker_b, "kind": "note", "text": "update"}),
    )
    .await
    .expect("organizer to worker without topic");
}
