use escape_store::Store;
use serde_json::Value;

/// Stored credential for `provider`, mirroring the runtime's
/// `credential_key`: the integration's active row wins, otherwise the first
/// non-empty key; OAuth values use `access_token`, other types `key`. Store
/// failures are logged and leave the provider's environment variables to the
/// LLM client.
pub(super) async fn stored_credential_key(store: &Store, provider: &str) -> Option<String> {
    let credentials = match store.list_credentials().await {
        Ok(credentials) => credentials,
        Err(error) => {
            tracing::warn!(%error, provider, "could not read stored credentials");
            return None;
        }
    };

    let mut fallback = None;
    for entry in credentials {
        if entry.get("integrationID").and_then(Value::as_str) != Some(provider) {
            continue;
        }
        let Some(value) = entry.get("value") else {
            continue;
        };
        let key = match value.get("type").and_then(Value::as_str) {
            Some("oauth") => value
                .get("access")
                .or_else(|| value.get("access_token"))
                .or_else(|| value.get("key")),
            _ => value
                .get("key")
                .or_else(|| value.get("access"))
                .or_else(|| value.get("access_token")),
        }
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty());
        let Some(key) = key else {
            continue;
        };
        if entry.get("active").and_then(Value::as_bool) == Some(true) {
            return Some(key.to_owned());
        }
        fallback.get_or_insert_with(|| key.to_owned());
    }
    fallback
}
