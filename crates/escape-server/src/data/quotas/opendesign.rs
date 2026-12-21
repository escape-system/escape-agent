//! `OpenDesign` session-cookie scope: resolution order, persistence and
//! clearing.

use escape_config::ConfigService;
use escape_store::{CredentialPatch, NewCredential, Store};
use escape_types::ApiError;
use serde_json::{Map, Value, json};

use crate::error::ErrorResponse;

use super::OPENDESIGN_SESSION_INTEGRATION_ID;
use super::credentials::credential_key_for;
use super::types::ManagementKeySource;

const OPENDESIGN_SESSION_CRED_ID: &str = "cred_opendesign_session";

pub(super) fn is_opendesign_id(provider_id: &str) -> bool {
    matches!(provider_id, "opendesign" | "open-design")
}

#[derive(Debug, Clone)]
pub(super) struct OpenDesignSessionToken {
    pub(super) token: String,
    pub(super) source: ManagementKeySource,
}

pub(super) fn resolve_opendesign_session_token(
    credentials: &[Value],
    config: Option<&ConfigService>,
) -> Option<OpenDesignSessionToken> {
    if let Ok(env_token) = std::env::var("OPENDESIGN_SESSION_TOKEN")
        && !env_token.trim().is_empty()
    {
        return Some(OpenDesignSessionToken {
            token: env_token,
            source: ManagementKeySource::Env,
        });
    }
    for entry in credentials {
        if entry
            .get("integrationID")
            .and_then(Value::as_str)
            .is_some_and(is_opendesign_id)
            && let Some(token) = entry
                .pointer("/value/metadata/sessionToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return Some(OpenDesignSessionToken {
                token: token.to_owned(),
                source: ManagementKeySource::Credential,
            });
        }
    }
    if let Some(token) = credential_key_for(OPENDESIGN_SESSION_INTEGRATION_ID, credentials) {
        return Some(OpenDesignSessionToken {
            token,
            source: ManagementKeySource::Credential,
        });
    }
    let merged = config.map(escape_config::ConfigService::merged);
    merged
        .as_ref()
        .and_then(|m| {
            m.pointer("/providers/opendesign/settings/sessionToken")
                .or_else(|| m.pointer("/providers/open-design/settings/sessionToken"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|token| OpenDesignSessionToken {
            token: token.to_owned(),
            source: ManagementKeySource::Config,
        })
}

/// Whether `OPENDESIGN_SESSION_TOKEN` currently owns the session cookie.
pub(super) fn is_env_managed(credentials: &[Value]) -> bool {
    resolve_opendesign_session_token(credentials, None)
        .is_some_and(|resolved| resolved.source == ManagementKeySource::Env)
}

/// The 409 body the UI reads as `data.kind == "env_managed"`.
pub(super) fn env_managed_error() -> ApiError {
    ApiError::new(
        409,
        "InvalidRequestError",
        "The OpenDesign session token is supplied by OPENDESIGN_SESSION_TOKEN and cannot be cleared from stored credentials",
    )
    .with("data", json!({ "kind": "env_managed" }))
}

/// Pick the credential a saved session token is written to (active first, else lowest id).
fn select_opendesign_credential(credentials: &[Value]) -> Option<&Value> {
    let mut fallback: Option<&Value> = None;
    for entry in credentials.iter().filter(|c| {
        c.get("integrationID")
            .and_then(Value::as_str)
            .is_some_and(is_opendesign_id)
    }) {
        if entry.get("active").and_then(Value::as_bool) == Some(true) {
            return Some(entry);
        }
        let lower_id = match fallback {
            None => true,
            Some(current) => {
                let current_id = current.get("id").and_then(Value::as_str).unwrap_or("");
                let candidate_id = entry.get("id").and_then(Value::as_str).unwrap_or("");
                candidate_id < current_id
            }
        };
        if lower_id {
            fallback = Some(entry);
        }
    }
    fallback
}

pub(super) async fn save_opendesign_session_token(
    store: &Store,
    token: &str,
) -> Result<(), ErrorResponse> {
    let credentials = store.list_credentials().await?;
    let mut updated_existing = false;
    if let Some(existing) = select_opendesign_credential(&credentials)
        && let Some(id) = existing.get("id").and_then(Value::as_str)
        && let Some(mut val) = existing.get("value").cloned()
        && let Some(obj) = val.as_object_mut()
    {
        let meta = obj
            .entry("metadata")
            .or_insert_with(|| Value::Object(Map::new()));
        if !meta.is_object() {
            *meta = Value::Object(Map::new());
        }
        if let Some(meta_map) = meta.as_object_mut() {
            meta_map.insert("sessionToken".to_owned(), Value::String(token.to_owned()));
            store
                .update_credential(
                    id,
                    CredentialPatch {
                        value: Some(val),
                        ..CredentialPatch::default()
                    },
                )
                .await?;
            updated_existing = true;
        }
    }

    if !updated_existing {
        let value = json!({ "type": "key", "key": token });
        if store
            .get_credential(OPENDESIGN_SESSION_CRED_ID)
            .await?
            .is_some()
        {
            store
                .update_credential(
                    OPENDESIGN_SESSION_CRED_ID,
                    CredentialPatch {
                        value: Some(value),
                        ..CredentialPatch::default()
                    },
                )
                .await?;
        } else {
            store
                .create_credential(NewCredential {
                    id: Some(OPENDESIGN_SESSION_CRED_ID.to_owned()),
                    integration_id: OPENDESIGN_SESSION_INTEGRATION_ID.to_owned(),
                    label: Some("OpenDesign Session Cookie".to_owned()),
                    value,
                    active: Some(true),
                })
                .await?;
        }
    }
    Ok(())
}

pub(super) async fn clear_opendesign_session_token(store: &Store) -> Result<(), ErrorResponse> {
    let credentials = store.list_credentials().await?;
    for entry in &credentials {
        if !entry
            .get("integrationID")
            .and_then(Value::as_str)
            .is_some_and(is_opendesign_id)
        {
            continue;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(mut val) = entry.get("value").cloned() else {
            continue;
        };
        if let Some(meta_map) = val.pointer_mut("/metadata").and_then(Value::as_object_mut)
            && meta_map.remove("sessionToken").is_some()
        {
            if meta_map.is_empty()
                && let Some(obj) = val.as_object_mut()
            {
                obj.remove("metadata");
            }
            store
                .update_credential(
                    id,
                    CredentialPatch {
                        value: Some(val),
                        ..CredentialPatch::default()
                    },
                )
                .await?;
        }
    }
    let _ = store.delete_credential(OPENDESIGN_SESSION_CRED_ID).await?;
    Ok(())
}
