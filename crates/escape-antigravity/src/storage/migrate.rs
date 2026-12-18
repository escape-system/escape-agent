//! Account pool schema migration (V1–V4) and email/token deduplication.

use super::{AccountMetadataV4, AccountStorageV4, CURRENT_STORAGE_VERSION, account_token_hash};
use crate::error::{AntigravityError, Result};
use std::collections::HashMap;

/// Migrate V1, V2, V3, or V4 JSON payloads into [`AccountStorageV4`].
pub fn migrate_to_v4(value: serde_json::Value) -> Result<AccountStorageV4> {
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);

    if version >= CURRENT_STORAGE_VERSION {
        let mut storage: AccountStorageV4 = serde_json::from_value(value).map_err(|err| {
            AntigravityError::Storage(format!("invalid v4 account storage: {err}"))
        })?;
        for acct in &mut storage.accounts {
            acct.ensure_token_hash();
        }
        deduplicate_accounts(&mut storage);
        return Ok(storage);
    }

    let accounts_raw = value
        .get("accounts")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut accounts = Vec::with_capacity(accounts_raw.len());
    for item in accounts_raw {
        if let Some(acct) = parse_legacy_account(&item) {
            accounts.push(acct);
        }
    }

    let active_index = value
        .get("activeIndex")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let active_index_by_family = value
        .get("activeIndexByFamily")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let mut migrated = AccountStorageV4 {
        version: CURRENT_STORAGE_VERSION,
        accounts,
        active_index,
        active_index_by_family,
    };
    deduplicate_accounts(&mut migrated);
    Ok(migrated)
}

fn opt_trimmed_str(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn parse_legacy_rate_limits(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> HashMap<String, i64> {
    let mut out = HashMap::new();
    if let Some(rl) = obj.get("rateLimitResetTimes").and_then(|v| v.as_object()) {
        for (k, v) in rl {
            if let Some(ts) = v.as_i64() {
                out.insert(k.clone(), ts);
            }
        }
    }
    if obj
        .get("isRateLimited")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        && let Some(ts) = obj
            .get("rateLimitResetTime")
            .and_then(serde_json::Value::as_i64)
    {
        out.insert("claude".to_owned(), ts);
        out.insert("gemini-antigravity".to_owned(), ts);
    }
    out
}

fn parse_legacy_account(item: &serde_json::Value) -> Option<AccountMetadataV4> {
    let obj = item.as_object()?;
    let refresh_token =
        opt_trimmed_str(obj, "refreshToken").or_else(|| opt_trimmed_str(obj, "refresh_token"))?;
    let mut acct = AccountMetadataV4 {
        email: opt_trimmed_str(obj, "email"),
        label: opt_trimmed_str(obj, "label"),
        refresh_token: refresh_token.clone(),
        project_id: obj
            .get("projectId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        managed_project_id: obj
            .get("managedProjectId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        added_at: obj
            .get("addedAt")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        last_used: obj
            .get("lastUsed")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        enabled: obj
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        rate_limit_reset_times: parse_legacy_rate_limits(obj),
        cached_tier: obj
            .get("cachedTier")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        cached_quota: obj
            .get("cachedQuota")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        verification_required: obj
            .get("verificationRequired")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        verification_required_at: obj
            .get("verificationRequiredAt")
            .and_then(serde_json::Value::as_i64),
        verification_required_reason: obj
            .get("verificationRequiredReason")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        verification_url: obj
            .get("verificationUrl")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        revoked: obj
            .get("revoked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        fingerprint: obj
            .get("fingerprint")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        fingerprint_history: obj
            .get("fingerprintHistory")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        token_hash: account_token_hash(&refresh_token),
        store_credential_id: obj
            .get("storeCredentialId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    };
    acct.ensure_token_hash();
    Some(acct)
}

pub(super) fn deduplicate_accounts(storage: &mut AccountStorageV4) {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut deduped: Vec<AccountMetadataV4> = Vec::with_capacity(storage.accounts.len());

    for mut acct in storage.accounts.drain(..) {
        acct.ensure_token_hash();
        let key = acct
            .email
            .as_ref()
            .filter(|e| !e.trim().is_empty())
            .map_or_else(
                || format!("tok:{}", acct.refresh_token),
                |e| format!("email:{}", e.trim().to_ascii_lowercase()),
            );

        if let Some(&idx) = by_key.get(&key) {
            if acct.last_used >= deduped[idx].last_used {
                // Keep store link & added_at if newer entry lacks them.
                if acct.store_credential_id.is_none() {
                    acct.store_credential_id
                        .clone_from(&deduped[idx].store_credential_id);
                }
                if acct.added_at == 0 {
                    acct.added_at = deduped[idx].added_at;
                }
                deduped[idx] = acct;
            }
        } else {
            let idx = deduped.len();
            by_key.insert(key, idx);
            deduped.push(acct);
        }
    }

    storage.accounts = deduped;
    if storage.accounts.is_empty() {
        storage.active_index = 0;
        storage.active_index_by_family.clear();
    } else {
        storage.active_index = storage.active_index.min(storage.accounts.len() - 1);
        for idx in storage.active_index_by_family.values_mut() {
            *idx = (*idx).min(storage.accounts.len() - 1);
        }
    }
}
