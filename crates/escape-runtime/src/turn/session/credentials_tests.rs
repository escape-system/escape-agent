use super::pool_key_from_row_with_hook;
use serde_json::json;

#[test]
fn google_credential_pool_skips_consumer_oauth_rows_and_keeps_api_keys() {
    let oauth_row = escape_store::CredentialRow {
        id: "cred_oauth".to_owned(),
        integration_id: "google".to_owned(),
        label: "default".to_owned(),
        value: json!({"type": "oauth", "access": "ya29.consumer-token"}),
        active: true,
    };
    assert!(pool_key_from_row_with_hook("google", oauth_row.clone(), false).is_none());
    let hooked = pool_key_from_row_with_hook("google", oauth_row, true)
        .expect("turn hook accepts google oauth");
    assert_eq!(hooked.credential_id.as_deref(), Some("cred_oauth"));

    let api_row = escape_store::CredentialRow {
        id: "cred_api".to_owned(),
        integration_id: "google".to_owned(),
        label: "paid".to_owned(),
        value: json!({"type": "api", "key": "AIzaPaidApiKey123"}),
        active: true,
    };
    let accepted =
        pool_key_from_row_with_hook("google", api_row, false).expect("paid key accepted");
    assert_eq!(accepted.credential_id.as_deref(), Some("cred_api"));
    assert_eq!(accepted.secret(), "AIzaPaidApiKey123");
}
