use std::sync::atomic::Ordering;

use axum::http::{Method, StatusCode};
use escape_server::router;
use escape_store::{NewCredential, NewMessage};
use escape_types::now_millis;
use serde_json::json;

use crate::harness::{harness_parts, state_from};
use crate::support::{
    assert_absent, assert_no_nulls, call, deactivate_credential, find_provider, provider_ids,
    rate_limit_snapshot, seed_inactive_credential, seed_usage,
};

/// Only providers with a genuinely active credential belong in the report:
/// historical usage, a captured rate-limit snapshot and a deactivated
/// credential are all insufficient, while env/config-only providers stay.
#[tokio::test]
async fn quotas_omit_providers_without_an_active_credential() {
    let parts = harness_parts().await;

    // (a) An inactive credential plus historical usage for a provider the
    // catalog does not even know: neither half may create a card.
    seed_inactive_credential(&parts.store, "cred_ghost", "ghost", "sk-ghost-1").await;
    seed_usage(&parts.store, "ses_ghost_usage", "ghost", 1_000).await;

    // (c) Captured rate-limit telemetry is not a connection: `moonshotai` owns
    // no credential and is not in the catalog, `uncredentialed` is in the
    // catalog but owns no credential, config key or env var.
    for provider_id in ["moonshotai", "uncredentialed"] {
        parts
            .llm_client
            .record_rate_limit(rate_limit_snapshot(provider_id));
    }
    seed_usage(&parts.store, "ses_uncred_usage", "uncredentialed", 2_000).await;

    let app = router(state_from(&parts));

    let (status, refreshed) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{refreshed:?}");
    let refreshed = refreshed.unwrap();
    assert_no_nulls(&refreshed, "$");
    assert_absent(&refreshed, "ghost");
    assert_absent(&refreshed, "moonshotai");
    assert_absent(&refreshed, "uncredentialed");

    // (d) An env-backed provider owns no credential row and must stay listed.
    let envonly = find_provider(&refreshed, "envonly");
    assert_eq!(envonly["connected"], true);
    assert_eq!(envonly["connectionSource"], "env");
    assert_eq!(envonly["status"], "local_only");
    assert_eq!(
        parts
            .upstream
            .counters
            .deepseek_balance
            .load(Ordering::SeqCst),
        1,
        "deepseek must be probed while its credential is active"
    );

    // (b) Deactivating the credential hides the provider and stops the probe.
    deactivate_credential(&parts.store, "cred_deepseek").await;
    let (status, after) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{after:?}");
    let after = after.unwrap();
    assert_no_nulls(&after, "$");
    assert_absent(&after, "deepseek");
    assert_eq!(
        provider_ids(&after),
        ["google", "opencode-go", "openrouter", "envonly"],
        "only actively connected providers remain: {after}"
    );
    assert_eq!(
        parts
            .upstream
            .counters
            .deepseek_balance
            .load(Ordering::SeqCst),
        1,
        "a deactivated credential must never be used as a probe key"
    );
}

/// A pool whose every account is disabled is not a connection: `google` must
/// disappear from the report and no upstream refresh may run for it.
#[tokio::test]
async fn quotas_hide_google_when_every_antigravity_account_is_disabled() {
    let parts = harness_parts().await;
    let app = router(state_from(&parts));

    let (status, before) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{before:?}");
    let before = before.unwrap();
    assert_no_nulls(&before, "$");
    let google = find_provider(&before, "google");
    assert_eq!(google["connected"], true);
    assert_eq!(google["connectionSource"], "oauth");
    let ag_probes = parts.upstream.counters.ag_quota.load(Ordering::SeqCst);
    assert!(ag_probes >= 1, "a usable account is probed");

    parts
        .antigravity
        .set_account_enabled("quota-user@example.com", false)
        .expect("account exists");

    let (status, after) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{after:?}");
    let after = after.unwrap();
    assert_no_nulls(&after, "$");
    assert_absent(&after, "google");
    assert_eq!(
        parts.upstream.counters.ag_quota.load(Ordering::SeqCst),
        ag_probes,
        "a pool with no usable account must not be probed"
    );
}

#[tokio::test]
async fn quotas_surface_nous_research_rate_limits_and_local_usage() {
    let mut parts = harness_parts().await;
    escape_llm::catalog::refresh::apply_builtin_providers(&mut parts.catalog);
    parts
        .store
        .create_credential(NewCredential {
            id: Some("cred_nous".to_owned()),
            integration_id: "nous".to_owned(),
            label: Some("Nous Research".to_owned()),
            value: json!({ "type": "key", "key": "sk-nous-test-1" }),
            active: Some(true),
        })
        .await
        .unwrap();
    let created = now_millis() - 60_000;
    parts
        .store
        .append_message(NewMessage {
            id: "msg_nous_usage".to_owned(),
            session_id: "ses_quota_history".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": "nous", "id": "google/gemini-4-hydrogen" },
                "tokens": { "input": 800, "output": 400, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "cost": 0.42,
                "time": { "created": created, "completed": created + 100 }
            }),
            time_created: created,
        })
        .await
        .unwrap();
    parts
        .llm_client
        .record_rate_limit(rate_limit_snapshot("nous"));

    let app = router(state_from(&parts));
    let (status, body) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    assert_no_nulls(&body, "$");

    let nous = find_provider(&body, "nous");
    assert_eq!(nous["name"], "Nous Research");
    assert_eq!(nous["connected"], true);
    assert_eq!(nous["connectionSource"], "credential");
    assert_eq!(nous["capability"], "rate_limit_headers_only");
    assert_eq!(nous["status"], "headers_only");
    assert!(
        nous["capabilityNote"]
            .as_str()
            .is_some_and(|text| text.contains("portal.nousresearch.com")),
        "{nous}"
    );
    assert_eq!(nous["rateLimit"]["requestsRemaining"], 59);
    assert_eq!(nous["keys"][0]["credentialID"], "cred_nous");
    assert!((nous["localUsage"]["day"]["costUsd"].as_f64().unwrap_or(0.0) - 0.42).abs() < 1e-6);
    assert_eq!(
        nous["localUsage"]["topModels"][0]["modelID"],
        "google/gemini-4-hydrogen"
    );
}
