use escape_store::{PolicyDeniedRow, Store, StoreError};

fn denial(id: &str, session: &str, mission: Option<&str>, created: i64) -> PolicyDeniedRow {
    PolicyDeniedRow {
        id: id.to_owned(),
        mission_id: mission.map(str::to_owned),
        session_id: session.to_owned(),
        actor_agent: Some("engineer".to_owned()),
        tool_call_id: Some(format!("call_{id}")),
        tool: Some("write".to_owned()),
        action: "fs.write".to_owned(),
        resource: "src/lib.rs".to_owned(),
        reason_code: "complex_side_effect_denied".to_owned(),
        alternative_json: Some(
            r#"{"kind":"delegate","description":"Delegate","agent":"organizer"}"#.to_owned(),
        ),
        source: "complex".to_owned(),
        message: format!("denied {id}"),
        created,
    }
}

#[tokio::test]
async fn policy_denied_rows_insert_filter_and_conflict() {
    let store = Store::open_memory().await.expect("memory store");
    store
        .insert_policy_denied(denial("evt_p1", "ses_a", Some("mis_1"), 1_000))
        .await
        .expect("insert p1");
    store
        .insert_policy_denied(PolicyDeniedRow {
            actor_agent: None,
            tool_call_id: None,
            tool: None,
            action: "fs.read".to_owned(),
            resource: "/secret".to_owned(),
            reason_code: "user_denied".to_owned(),
            alternative_json: None,
            source: "permission".to_owned(),
            message: "user denied".to_owned(),
            ..denial("evt_p2", "ses_b", None, 2_000)
        })
        .await
        .expect("insert p2");
    store
        .insert_policy_denied(denial("evt_p3", "ses_a", Some("mis_1"), 1_500))
        .await
        .expect("insert p3");
    store
        .insert_policy_denied(denial("evt_p0", "ses_a", Some("mis_1"), 1_500))
        .await
        .expect("insert p0");

    let all = store.list_policy_denied(None, None, 0).await.expect("all");
    assert_eq!(
        all.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["evt_p2", "evt_p3", "evt_p0", "evt_p1"]
    );
    let p2 = all.iter().find(|row| row.id == "evt_p2").expect("p2");
    assert_eq!(p2.mission_id, None);
    assert_eq!(p2.actor_agent, None);
    assert_eq!(p2.tool_call_id, None);
    assert_eq!(p2.tool, None);
    assert_eq!(p2.alternative_json, None);
    let p1 = all.iter().find(|row| row.id == "evt_p1").expect("p1");
    assert_eq!(p1.mission_id.as_deref(), Some("mis_1"));
    assert_eq!(p1.session_id, "ses_a");
    assert_eq!(p1.actor_agent.as_deref(), Some("engineer"));
    assert_eq!(p1.tool_call_id.as_deref(), Some("call_evt_p1"));
    assert_eq!(p1.tool.as_deref(), Some("write"));
    assert_eq!(p1.action, "fs.write");
    assert_eq!(p1.resource, "src/lib.rs");
    assert_eq!(p1.reason_code, "complex_side_effect_denied");
    assert!(
        p1.alternative_json
            .as_deref()
            .expect("alternative")
            .contains("\"agent\":\"organizer\"")
    );
    assert_eq!(p1.source, "complex");
    assert_eq!(p1.message, "denied evt_p1");
    assert_eq!(p1.created, 1_000);

    let session_a = store
        .list_policy_denied(Some("ses_a"), None, 0)
        .await
        .expect("session a");
    assert_eq!(
        session_a
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_p3", "evt_p0", "evt_p1"]
    );
    let mission_1 = store
        .list_policy_denied(None, Some("mis_1"), 0)
        .await
        .expect("mission 1");
    assert_eq!(mission_1.len(), 3);
    let both = store
        .list_policy_denied(Some("ses_a"), Some("mis_1"), 0)
        .await
        .expect("both filters");
    assert_eq!(both.len(), 3);
    let other = store
        .list_policy_denied(Some("ses_b"), Some("mis_1"), 0)
        .await
        .expect("mismatched filters");
    assert!(other.is_empty());
    let limited = store
        .list_policy_denied(None, None, 1)
        .await
        .expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "evt_p2");

    let duplicate = store
        .insert_policy_denied(denial("evt_p1", "ses_a", Some("mis_1"), 9_000))
        .await
        .expect_err("duplicate id");
    assert!(matches!(duplicate, StoreError::Conflict(_)));
    let empty = store
        .insert_policy_denied(denial("  ", "ses_a", Some("mis_1"), 9_000))
        .await
        .expect_err("empty id");
    assert!(matches!(empty, StoreError::Invalid(_)));
}

#[tokio::test]
async fn delivery_claims_are_idempotent_and_prefix_count_is_literal() {
    let store = Store::open_memory().await.expect("memory store");
    assert!(
        store
            .claim_delivery(
                "resume:mis_1:chk_1",
                "mis_1",
                "in",
                Some("ses_a"),
                "chk_1",
                1_000
            )
            .await
            .expect("first claim")
    );
    assert!(
        !store
            .claim_delivery(
                "resume:mis_1:chk_1",
                "mis_other",
                "out",
                None,
                "chk_changed",
                9_999
            )
            .await
            .expect("duplicate claim"),
        "duplicate key must not overwrite the original claim"
    );
    assert!(
        store
            .claim_delivery("resume:mis_1:chk_2", "mis_1", "out", None, "job_1", 2_000)
            .await
            .expect("claim chk_2")
    );
    assert!(
        store
            .claim_delivery(
                "resume:mis_a:chk_1",
                "mis_a",
                "in",
                Some("ses_a"),
                "chk_a",
                1_500
            )
            .await
            .expect("claim underscore key")
    );
    assert!(
        store
            .claim_delivery(
                "verify:mis_1:sha:recipe",
                "mis_1",
                "out",
                Some("ses_a"),
                "job_2",
                2_500
            )
            .await
            .expect("claim verify")
    );

    assert_eq!(
        store
            .count_delivery_prefix("resume:")
            .await
            .expect("resume prefix"),
        3
    );
    assert_eq!(
        store
            .count_delivery_prefix("resume:mis_1:")
            .await
            .expect("mis_1 prefix"),
        2,
        "underscore in prefix must match literally, not as a LIKE wildcard"
    );
    assert_eq!(store.count_delivery_prefix("").await.expect("empty"), 4);
    assert_eq!(
        store
            .count_delivery_prefix("missing:")
            .await
            .expect("missing"),
        0
    );

    let deliveries = store
        .list_deliveries("mis_1", 0)
        .await
        .expect("mission deliveries");
    assert_eq!(
        deliveries
            .iter()
            .map(|row| row.idempotency_key.as_str())
            .collect::<Vec<_>>(),
        vec![
            "verify:mis_1:sha:recipe",
            "resume:mis_1:chk_2",
            "resume:mis_1:chk_1"
        ]
    );
    let first = deliveries.last().expect("first claim");
    assert_eq!(first.mission_id, "mis_1");
    assert_eq!(first.direction, "in");
    assert_eq!(first.session_id.as_deref(), Some("ses_a"));
    assert_eq!(first.ref_id, "chk_1");
    assert_eq!(first.created, 1_000);
    let limited = store
        .list_deliveries("mis_1", 2)
        .await
        .expect("limited deliveries");
    assert_eq!(limited.len(), 2);
    assert_eq!(limited[0].idempotency_key, "verify:mis_1:sha:recipe");

    for (key, mission, direction, ref_id) in [
        ("", "mis_1", "in", "r"),
        ("k", "", "in", "r"),
        ("k", "mis_1", "sideways", "r"),
        ("k", "mis_1", "in", ""),
    ] {
        let error = store
            .claim_delivery(key, mission, direction, None, ref_id, 3_000)
            .await
            .expect_err("invalid claim");
        assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    }
}
