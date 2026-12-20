use serde_json::json;

use super::*;
use crate::{NewMessage, NewSession};

async fn seed(store: &Store) {
    store
        .create_session(NewSession {
            id: "ses_usage".to_owned(),
            parent_id: None,
            project_id: "prj_usage".to_owned(),
            directory: "/tmp/usage".to_owned(),
            title: None,
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            time_created: 1_000,
        })
        .await
        .expect("session");
}

async fn append(store: &Store, id: &str, kind: &str, data: serde_json::Value, at: i64) {
    store
        .append_message(NewMessage {
            id: id.to_owned(),
            session_id: "ses_usage".to_owned(),
            kind: kind.to_owned(),
            data,
            time_created: at,
        })
        .await
        .expect("message");
}

#[tokio::test]
async fn rollup_sums_assistant_rows_and_ignores_other_types() {
    let store = Store::open_memory().await.expect("memory store");
    seed(&store).await;
    append(
        &store,
        "msg_a1",
        "assistant",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 0.5,
            "tokens": {"input": 100, "output": 20, "reasoning": 5}
        }),
        2_000,
    )
    .await;
    append(
        &store,
        "msg_a2",
        "assistant",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 0.25,
            "tokens": {"input": 50, "output": 10}
        }),
        3_000,
    )
    .await;
    // No cost and no tokens: one request with zero spend.
    append(
        &store,
        "msg_b1",
        "assistant",
        json!({"model": {"providerID": "opencode-go", "id": "glm-5.3-flash"}}),
        4_000,
    )
    .await;
    // A user row carrying a model must not count as usage.
    append(
        &store,
        "msg_user",
        "user",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 99.0
        }),
        5_000,
    )
    .await;
    // An assistant row without a model id is skipped by the WHERE clause.
    append(
        &store,
        "msg_no_model",
        "assistant",
        json!({"cost": 7.0}),
        6_000,
    )
    .await;

    let usage = store.model_usage(0).await.expect("rollup");
    assert_eq!(usage.len(), 2);
    let google = usage
        .iter()
        .find(|row| row.model_id == "gemini-3-pro")
        .expect("google row");
    assert_eq!(google.provider_id, "google");
    assert_eq!(google.requests, 2);
    assert_eq!(google.tokens_in, 150);
    assert_eq!(google.tokens_out, 30);
    assert_eq!(google.tokens_reasoning, 5);
    assert!((google.cost - 0.75).abs() < 1e-9, "cost {}", google.cost);

    let glm = usage
        .iter()
        .find(|row| row.model_id == "glm-5.3-flash")
        .expect("glm row");
    assert_eq!(glm.provider_id, "opencode-go");
    assert_eq!(glm.requests, 1);
    assert_eq!(glm.tokens_in, 0);
    assert_eq!(glm.tokens_out, 0);
    assert_eq!(glm.tokens_reasoning, 0);
    assert!(glm.cost.abs() < 1e-9, "cost {}", glm.cost);
}

#[tokio::test]
async fn rollup_honours_the_since_bound() {
    let store = Store::open_memory().await.expect("memory store");
    seed(&store).await;
    append(
        &store,
        "msg_old",
        "assistant",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 1.0
        }),
        1_000,
    )
    .await;
    append(
        &store,
        "msg_new",
        "assistant",
        json!({
            "model": {"providerID": "opencode-go", "id": "glm-5.3-flash"},
            "cost": 2.0
        }),
        9_000,
    )
    .await;
    let recent = store.model_usage(5_000).await.expect("rollup");
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].model_id, "glm-5.3-flash");
}

async fn seed_window_test_data(store: &Store, now_ms: i64) {
    for (id, parent_id, time_created) in [
        ("ses_primary", None, 10_000_i64),
        ("ses_fork", Some("ses_primary".to_owned()), 1_000_000_000),
    ] {
        store
            .create_session(NewSession {
                id: id.to_owned(),
                parent_id,
                project_id: "prj_usage".to_owned(),
                directory: "/tmp/usage".to_owned(),
                title: None,
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created,
            })
            .await
            .expect("session");
    }
    let rows = [
        (
            "m_5h",
            "ses_primary",
            json!({
                "model": {"providerID": "anthropic", "id": "claude-sonnet-4"},
                "cost": 1.25,
                "tokens": {"input": 10, "output": 20, "reasoning": 5, "cache": {"read": 3, "write": 2}}
            }),
            now_ms - 60_000,
        ),
        (
            "m_day",
            "ses_primary",
            json!({
                "model": {"providerID": "anthropic", "id": "claude-sonnet-4"},
                "cost": 0.5,
                "tokens": {"input": 40, "output": 10}
            }),
            now_ms - 10 * 3_600_000,
        ),
        (
            "m_month_nomodel",
            "ses_primary",
            json!({
                "model": {"providerID": "anthropic"},
                "cost": 0.25,
                "tokens": {"input": 100}
            }),
            now_ms - 20 * 86_400_000,
        ),
        (
            "m_old",
            "ses_primary",
            json!({
                "model": {"providerID": "anthropic", "id": "claude-opus-4"},
                "cost": 2.0,
                "tokens": {"input": 200, "output": 50}
            }),
            now_ms - 45 * 86_400_000,
        ),
        (
            "m_prefork",
            "ses_fork",
            json!({
                "model": {"providerID": "anthropic", "id": "claude-sonnet-4"},
                "cost": 999.0,
                "tokens": {"input": 9999}
            }),
            500_000_000,
        ),
        (
            "m_fork_live",
            "ses_fork",
            json!({
                "model": {"providerID": "openai", "id": "gpt-5"},
                "cost": 3.0,
                "tokens": {"input": 70, "output": 30}
            }),
            now_ms - 60_000,
        ),
    ];
    for (id, sid, data, at) in rows {
        store
            .append_message(NewMessage {
                id: id.to_owned(),
                session_id: sid.to_owned(),
                kind: "assistant".to_owned(),
                data,
                time_created: at,
            })
            .await
            .expect("append");
    }
}

#[tokio::test]
async fn local_provider_usage_and_scoped_model_usage_match_windows_and_fork_boundary() {
    let store = Store::open_memory().await.expect("memory store");
    let now_ms = 5_000_000_000_i64;
    seed_window_test_data(&store, now_ms).await;

    let local = store
        .local_provider_usage(now_ms)
        .await
        .expect("local usage");
    let anthropic_rows: Vec<&LocalModelUsageRow> = local
        .iter()
        .filter(|r| r.provider_id == "anthropic")
        .collect();
    let sonnet = anthropic_rows
        .iter()
        .find(|r| r.model_id == "claude-sonnet-4")
        .expect("sonnet row");
    assert_eq!(sonnet.five_hours.steps, 1);
    assert_eq!(sonnet.five_hours.input_tokens, 10);
    assert_eq!(sonnet.five_hours.cache_read_tokens, 3);
    assert_eq!(sonnet.five_hours.cache_write_tokens, 2);
    assert_eq!(sonnet.day.steps, 2);
    assert_eq!(sonnet.day.input_tokens, 50);
    assert_eq!(sonnet.all_time.steps, 2);

    let no_model = anthropic_rows
        .iter()
        .find(|r| r.model_id.is_empty())
        .expect("missing model id still rolls up at provider level");
    assert_eq!(no_model.month.steps, 1);
    assert_eq!(no_model.month.input_tokens, 100);
    assert_eq!(no_model.week.steps, 0);

    let opus = anthropic_rows
        .iter()
        .find(|r| r.model_id == "claude-opus-4")
        .expect("opus row");
    assert_eq!(opus.month.steps, 0);
    assert_eq!(opus.all_time.steps, 1);

    let scoped_primary = store
        .model_usage_for_sessions(&["ses_primary".to_owned()], 0)
        .await
        .expect("scoped primary");
    assert!(
        scoped_primary.iter().all(|r| r.provider_id == "anthropic"),
        "forked session openai usage must not leak into ses_primary scope: {scoped_primary:?}"
    );
    let scoped_fork = store
        .model_usage_for_sessions(&["ses_fork".to_owned()], 1_000_000_000)
        .await
        .expect("scoped fork");
    assert_eq!(scoped_fork.len(), 1);
    assert_eq!(scoped_fork[0].model_id, "gpt-5");
}

#[tokio::test]
async fn local_key_usage_groups_by_credential_and_skips_unattributed_rows() {
    let store = Store::open_memory().await.expect("memory store");
    let now_ms = 5_000_000_000_i64;
    seed_window_test_data(&store, now_ms).await;

    store
        .append_message(NewMessage {
            id: "msg_cred_1".to_owned(),
            session_id: "ses_primary".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": {
                    "providerID": "opencode-go",
                    "id": "glm-5",
                    "credentialID": "cred_go_1"
                },
                "cost": 1.25,
                "time": { "created": now_ms - 10_000 }
            }),
            time_created: now_ms - 10_000,
        })
        .await
        .expect("append cred 1");
    store
        .append_message(NewMessage {
            id: "msg_cred_2".to_owned(),
            session_id: "ses_primary".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": {
                    "providerID": "opencode-go",
                    "id": "glm-5",
                    "credentialID": "cred_go_2"
                },
                "cost": 0.40,
                "time": { "created": now_ms - 5_000 }
            }),
            time_created: now_ms - 5_000,
        })
        .await
        .expect("append cred 2");
    store
        .append_message(NewMessage {
            id: "msg_cred_none".to_owned(),
            session_id: "ses_primary".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": {
                    "providerID": "opencode-go",
                    "id": "glm-5"
                },
                "cost": 9.99,
                "time": { "created": now_ms - 2_000 }
            }),
            time_created: now_ms - 2_000,
        })
        .await
        .expect("append unattributed");

    let rows = store.local_key_usage().await.expect("key usage");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let k1 = rows
        .iter()
        .find(|r| r.credential_id == "cred_go_1")
        .expect("cred_go_1");
    assert_eq!(k1.provider_id, "opencode-go");
    assert_eq!(k1.requests, 1);
    assert!((k1.cost_usd - 1.25).abs() < 1e-6);

    let k2 = rows
        .iter()
        .find(|r| r.credential_id == "cred_go_2")
        .expect("cred_go_2");
    assert_eq!(k2.requests, 1);
    assert!((k2.cost_usd - 0.40).abs() < 1e-6);
}

#[tokio::test]
async fn model_usage_query_plan_uses_assistant_time_index() {
    let store = Store::open_memory().await.expect("memory store");
    seed(&store).await;
    append(
        &store,
        "msg_old",
        "assistant",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 1.0,
            "time": { "created": 1_000 }
        }),
        1_000,
    )
    .await;
    append(
        &store,
        "msg_new",
        "assistant",
        json!({
            "model": {"providerID": "google", "id": "gemini-3-pro"},
            "cost": 2.5,
            "tokens": {"input": 10, "output": 5},
            "time": { "created": 9_000 }
        }),
        9_000,
    )
    .await;

    let plan: Vec<String> = store
        .read(|connection| {
            let mut stmt = connection.prepare(&format!("EXPLAIN QUERY PLAN {SQL}"))?;
            let rows = stmt
                .query_map(rusqlite::params![5_000_i64, 2_000_i64], |row| {
                    row.get::<_, String>(3)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .expect("explain query plan");
    assert!(
        plan.iter()
            .any(|detail| detail.contains("message_assistant_time_idx")),
        "expected message_assistant_time_idx in query plan: {plan:?}"
    );

    let rows = store.model_usage(5_000).await.expect("model_usage");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].requests, 1);
    assert!((rows[0].cost - 2.5).abs() < 1e-9);
}
