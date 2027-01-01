
#[tokio::test]
async fn session_write_interrupt_only_stops_cleanly_and_digest_raw_works_without_scribe() {
    let harness = Harness::new(
        vec![text_script("child finished task cleanly")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let write = subagent_tool(&harness, "session_write");
    let digest = subagent_tool(&harness, "digest");
    let root_ctx = tool_context(&harness, &harness.session);

    let child_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "general", "description": "worker", "prompt": "do work", "background": false}),
        )
        .await
        .expect("spawn")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();

    let before_inbox = harness
        .store
        .list_inbox(&child_id)
        .await
        .expect("inbox")
        .len();
    let stopped = write
        .execute(
            &root_ctx,
            json!({"session_id": child_id, "interrupt": true}),
        )
        .await
        .expect("interrupt-only session_write succeeds without text");
    let stop_meta = stopped.metadata.expect("meta");
    assert_eq!(stop_meta["sessionID"], child_id);
    assert_eq!(stop_meta["interrupted"], false);
    assert_eq!(
        harness
            .store
            .list_inbox(&child_id)
            .await
            .expect("inbox")
            .len(),
        before_inbox,
        "interrupt-only stop must not enqueue a fake prompt"
    );

    // `digest(raw=true)` returns deterministic paginated output even with no scribe configured.
    let raw_digest = digest
        .execute(
            &root_ctx,
            json!({"session_id": child_id, "raw": true, "offset": 0, "limit": 200}),
        )
        .await
        .expect("digest(raw=true) works without scribe model");
    let text = raw_digest.output.expect("raw output");
    assert!(
        text.contains("child finished task cleanly"),
        "raw digest must include child transcript: {text}"
    );
    assert_eq!(raw_digest.metadata.expect("meta")["raw"], true);

    let paged = digest
        .execute(
            &root_ctx,
            json!({"session_id": child_id, "raw": true, "offset": 0, "limit": 10}),
        )
        .await
        .expect("raw digest pagination works");
    let paged_text = paged.output.expect("paged output");
    assert!(
        paged_text.contains("offset=10"),
        "paged raw digest must advertise next offset: {paged_text}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn peer_group_grants_asymmetric_answer_multi_organizer_isolation_and_dead_coord_escalation() {
    let harness = Harness::new(
        vec![
            text_script("org A ready"),
            text_script("org B ready"),
            text_script("w1 ready"),
            text_script("w2 ready"),
            text_script("w3 ready"),
            text_script("b_worker ready"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false, "siblings": {"wake": false}}}),
        None,
    )
    .await;
    enable_l4(&harness).await;

    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");
    let write = subagent_tool(&harness, "session_write");
    let roster = subagent_tool(&harness, "roster");
    let root_ctx = tool_context(&harness, &harness.session);

    let org_a = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org A", "prompt": "go", "background": false}),
        )
        .await
        .expect("org A")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let org_b = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org B", "prompt": "go", "background": false}),
        )
        .await
        .expect("org B")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let org_a_ctx = tool_context(&harness, &org_a);
    let org_b_ctx = tool_context(&harness, &org_b);

    // Group peer grants: w1 has `allow_peers: ["group:wave-1"]`, w2 is in `wave-1`, w3 is in `wave-2`.
    let w1 = spawn
        .execute(
            &org_a_ctx,
            json!({
                "agent": "general",
                "description": "w1",
                "prompt": "go",
                "group": "wave-1",
                "allow_peers": ["group:wave-1"],
                "background": false
            }),
        )
        .await
        .expect("w1")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let w2 = spawn
        .execute(
            &org_a_ctx,
            json!({
                "agent": "general",
                "description": "w2",
                "prompt": "go",
                "group": "wave-1",
                "background": false
            }),
        )
        .await
        .expect("w2")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let w3 = spawn
        .execute(
            &org_a_ctx,
            json!({
                "agent": "general",
                "description": "w3",
                "prompt": "go",
                "group": "wave-2",
                "background": false
            }),
        )
        .await
        .expect("w3")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_worker = spawn
        .execute(
            &org_b_ctx,
            json!({
                "agent": "general",
                "description": "b_worker",
                "prompt": "go",
                "background": false
            }),
        )
        .await
        .expect("b_worker")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();

    // w1 -> w2 (same group) succeeds and carries messageID + topic + request_reply.
    let ask = talk
        .execute(
            &tool_context(&harness, &w1),
            json!({
                "to": w2,
                "kind": "question",
                "topic": "api",
                "request_reply": true,
                "text": "what schema version?"
            }),
        )
        .await
        .expect("group:wave-1 allows w1 -> w2");
    let ask_id = ask
        .metadata
        .as_ref()
        .and_then(|m| m["messageID"].as_str())
        .expect("messageID metadata")
        .to_owned();
    assert!(
        ask.output.as_deref().unwrap_or_default().contains(&ask_id),
        "question output includes messageID"
    );

    // w1 -> w3 (different group) is denied.
    let cross_group = talk
        .execute(
            &tool_context(&harness, &w1),
            json!({"to": w3, "kind": "note", "text": "wrong wave"}),
        )
        .await
        .expect_err("group:wave-1 must not reach wave-2");
    assert_eq!(denial_reason(&cross_group), "peer_messaging_denied");

    // Asymmetric reply: w2 (no allow_peers) CAN answer w1 (`kind: "answer"`),
    // while unsolicited `kind: "note"` stays denied!
    let unsolicited = talk
        .execute(
            &tool_context(&harness, &w2),
            json!({"to": w1, "kind": "note", "text": "unsolicited"}),
        )
        .await
        .expect_err("unsolicited note stays denied");
    assert_eq!(denial_reason(&unsolicited), "peer_messaging_denied");

    talk.execute(
        &tool_context(&harness, &w2),
        json!({
            "to": w1,
            "kind": "answer",
            "reply_to": ask_id,
            "text": "schema v2"
        }),
    )
    .await
    .expect("asymmetric answer reply back to granting peer succeeds");

    // Multi-organizer isolation: Org A cannot talk/write to Org B's worker,
    // and Org A's roster excludes Org B's worker.
    assert!(
        talk.execute(
            &org_a_ctx,
            json!({"to": b_worker, "kind": "note", "text": "cross org"}),
        )
        .await
        .is_err(),
        "org A must not talk to org B's worker"
    );
    assert!(
        write
            .execute(
                &org_a_ctx,
                json!({"session_id": b_worker, "text": "cross org write"}),
            )
            .await
            .is_err(),
        "org A must not session_write org B's worker"
    );
    let org_a_roster = roster.execute(&org_a_ctx, json!({})).await.expect("roster");
    let org_a_meta = org_a_roster.metadata.expect("meta");
    let org_a_siblings = org_a_meta["siblings"].as_array().expect("siblings").clone();
    assert!(
        org_a_siblings.iter().all(|c| c["id"] != b_worker),
        "org A roster must exclude org B's workers: {org_a_siblings:?}"
    );
    assert!(
        org_a_siblings.iter().any(|c| c["id"] == w1),
        "org A roster must include its own managed workers: {org_a_siblings:?}"
    );

    // Dead-coordinator escalation: while org_a is idle, w1 -> root is denied;
    // once org_a is marked terminal `failed`, w1 -> root succeeds!
    assert!(
        talk.execute(
            &tool_context(&harness, &w1),
            json!({"to": harness.session, "kind": "note", "text": "bypass"}),
        )
        .await
        .is_err(),
        "worker cannot bypass live organizer"
    );
    harness
        .store
        .mark_session_idle(&org_a, escape_types::now_millis(), "failed")
        .await
        .expect("mark org_a failed");
    talk.execute(
        &tool_context(&harness, &w1),
        json!({"to": harness.session, "kind": "note", "text": "coordinator failed; escalating"}),
    )
    .await
    .expect("worker can escalate to root once coordinator is failed");
}

#[tokio::test]
async fn organizer_builtin_denies_automation_tools() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let org = harness.config.config.agent("organizer").expect("organizer");
    let perm = org
        .get("permission")
        .or_else(|| org.get("permissions"))
        .expect("organizer permission rules");
    let serialized = perm.to_string();
    assert!(
        serialized.contains("automation"),
        "organizer builtin permission rules must deny automation: {serialized}"
    );
}
