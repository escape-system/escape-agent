use escape_types::ModelRef;
use serde_json::Value;

use crate::runtime::Runtime;

pub(in crate::turn) enum CredentialPoolStatus {
    Ready(Vec<escape_llm::PoolKey>),
    AllCooling {
        kind: escape_llm::FailureKind,
        retry_after_ms: u64,
    },
    Empty,
}

impl Runtime {
    /// Distinguish a provider with zero configured credentials (`Empty`, e.g.
    /// keyless local endpoints or fake test clients) from a provider whose
    /// configured keys all happen to be cooling down (`AllCooling`), so
    /// callers never fall back to sending an unauthenticated request when
    /// credentials exist.
    ///
    /// Store failures are logged and treated as "no stored key"; the client
    /// additionally falls back to the provider's environment variables. Key
    /// material never leaves [`escape_llm::PoolKey`].
    pub(in crate::turn) async fn credential_pool_status_for(
        &self,
        provider: &str,
        preferred_credential_id: Option<&str>,
        now_ms: i64,
    ) -> CredentialPoolStatus {
        let mut keys: Vec<escape_llm::PoolKey> = Vec::new();
        let has_hook = self.inner.config.client.hook().is_some();
        match self.inner.config.store.credential_pool(provider).await {
            Ok(rows) => {
                for row in rows {
                    if let Some(entry) = pool_key_from_row_with_hook(provider, row, has_hook) {
                        keys.push(entry);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, provider, "could not read the stored credential pool");
            }
        }

        // The environment key is a credential too, just without a stored row:
        // it gets `credential_id: None` and its own cooldown slot. It is only
        // appended when it carries material no stored row already provides, so
        // a rotation never retries the same secret under a second identity.
        if let Some(key) = self.env_credential_key(provider)
            && !keys.iter().any(|entry| entry.secret() == key)
        {
            keys.push(escape_llm::PoolKey::new(None, key));
        }

        if keys.is_empty() {
            return CredentialPoolStatus::Empty;
        }

        let candidate_ids: Vec<Option<String>> = keys
            .iter()
            .map(|entry| entry.credential_id.clone())
            .collect();
        let mut ordered = self.key_pool().select(provider, keys, now_ms);
        if ordered.is_empty() {
            let entries = self.key_pool().entries(now_ms);
            let soonest = entries
                .into_iter()
                .filter(|entry| {
                    entry.provider.eq_ignore_ascii_case(provider)
                        && candidate_ids
                            .iter()
                            .any(|cid| cid.as_deref() == entry.credential_id.as_deref())
                })
                .min_by_key(|entry| entry.until_ms);
            let (kind, retry_after_ms) = match soonest {
                Some(entry) => (
                    entry.kind,
                    u64::try_from(entry.until_ms.saturating_sub(now_ms).max(1_000))
                        .unwrap_or(1_000),
                ),
                None => (escape_llm::FailureKind::RateLimit, 1_000),
            };
            return CredentialPoolStatus::AllCooling {
                kind,
                retry_after_ms,
            };
        }

        let Some(pref) = preferred_credential_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return CredentialPoolStatus::Ready(ordered);
        };
        let pos = if pref == "env" {
            ordered
                .iter()
                .position(|entry| entry.credential_id.is_none())
        } else {
            ordered
                .iter()
                .position(|entry| entry.credential_id.as_deref() == Some(pref))
        };
        if let Some(idx) = pos
            && idx > 0
        {
            let chosen = ordered.remove(idx);
            ordered.insert(0, chosen);
        }
        CredentialPoolStatus::Ready(ordered)
    }

    /// The provider's environment credential, resolved through the catalog's
    /// `env` list exactly like [`escape_llm::ResolvedModel::api_key_from_env`].
    fn env_credential_key(&self, provider: &str) -> Option<String> {
        self.inner
            .config
            .catalog
            .provider(provider)?
            .env
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
    }
}

fn normalize_key_token(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn match_credential_key(
    provider: &str,
    raw: &str,
    rows: &[escape_store::CredentialRow],
    has_env: bool,
) -> Result<Option<String>, String> {
    if raw.eq_ignore_ascii_case("env") {
        return if has_env {
            Ok(Some("env".to_owned()))
        } else {
            Err(format!(
                "InvalidKeyError: provider `{provider}` has no environment key set"
            ))
        };
    }
    if let Some(exact) = rows.iter().find(|r| r.id == raw) {
        return Ok(Some(exact.id.clone()));
    }
    let exact_labels: Vec<&escape_store::CredentialRow> = rows
        .iter()
        .filter(|r| {
            let trimmed = r.label.trim();
            !trimmed.is_empty() && trimmed.eq_ignore_ascii_case(raw)
        })
        .collect();
    if exact_labels.len() == 1 {
        return Ok(Some(exact_labels[0].id.clone()));
    }
    if exact_labels.len() > 1 {
        let ids: Vec<&str> = exact_labels.iter().map(|r| r.id.as_str()).collect();
        return Err(format!(
            "AmbiguousKeyError: multiple credentials for `{provider}` match label `{raw}` ({}); pass the credentialID instead",
            ids.join(", ")
        ));
    }
    let raw_norm = normalize_key_token(raw);
    if !raw_norm.is_empty() {
        let norm_labels: Vec<&escape_store::CredentialRow> = rows
            .iter()
            .filter(|r| {
                let label_norm = normalize_key_token(&r.label);
                !label_norm.is_empty() && label_norm == raw_norm
            })
            .collect();
        if norm_labels.len() == 1 {
            return Ok(Some(norm_labels[0].id.clone()));
        }
        if norm_labels.len() > 1 {
            let ids: Vec<&str> = norm_labels.iter().map(|r| r.id.as_str()).collect();
            return Err(format!(
                "AmbiguousKeyError: multiple credentials for `{provider}` match label `{raw}` ({}); pass the credentialID instead",
                ids.join(", ")
            ));
        }
    }
    let is_default_alias = matches!(
        raw_norm.as_str(),
        "default" | "primary" | "active" | "inherit" | "parent" | "none" | "null"
    ) || (!raw_norm.is_empty() && raw_norm == normalize_key_token(provider));
    if is_default_alias && (!rows.is_empty() || has_env) {
        return Ok(None);
    }
    let mut available: Vec<String> = rows
        .iter()
        .map(|r| {
            let trimmed = r.label.trim();
            if trimmed.is_empty() {
                r.id.clone()
            } else {
                format!("{} ({trimmed})", r.id)
            }
        })
        .collect();
    if has_env {
        available.push("env".to_owned());
    }
    Err(format!(
        "InvalidKeyError: unknown key `{raw}` for provider `{provider}`; available: [{}]",
        available.join(", ")
    ))
}

fn balanced_healthy_key(
    key_pool: &escape_llm::KeyPool,
    provider: &str,
    rows: &[escape_store::CredentialRow],
    has_env: bool,
    now_ms: i64,
) -> Option<String> {
    let mut candidates: Vec<Option<String>> = rows.iter().map(|r| Some(r.id.clone())).collect();
    if has_env {
        candidates.push(None);
    }
    key_pool
        .pick_balanced_credential(provider, &candidates, now_ms)
        .map(|picked| picked.unwrap_or_else(|| "env".to_owned()))
}

fn usable_credential_row(
    provider: &str,
    row: &escape_store::CredentialRow,
    has_transport_hook: bool,
) -> bool {
    // Consumer Antigravity OAuth tokens must never be sent as direct Gemini
    // Developer API keys when Antigravity OAuth attachment is disabled.
    has_transport_hook
        || !provider.eq_ignore_ascii_case("google")
        || row.value.get("type").and_then(Value::as_str) != Some("oauth")
}

impl Runtime {
    /// Resolve a child spawn's credential selection from an explicit `key`
    /// argument (credential id, label, normalized label, `"auto"`/`"rotate"`,
    /// provider alias, or `"env"`), or automatically balance healthy non-cooling
    /// keys across parallel spawns when no sticky healthy parent key applies.
    pub(crate) async fn resolve_spawn_credential(
        &self,
        provider: &str,
        requested_key: Option<&str>,
        parent_model: Option<&ModelRef>,
        inherit_parent: bool,
    ) -> Result<Option<String>, String> {
        let now_ms = escape_types::now_millis();
        let has_hook = self.inner.config.client.hook().is_some();
        let raw_rows = self
            .inner
            .config
            .store
            .credential_pool(provider)
            .await
            .unwrap_or_default();
        let pool_rows: Vec<escape_store::CredentialRow> = raw_rows
            .iter()
            .filter(|row| usable_credential_row(provider, row, has_hook))
            .cloned()
            .collect();
        let has_env = self.env_credential_key(provider).is_some();

        if pool_rows.is_empty() && !has_env && !raw_rows.is_empty() {
            let has_provider_config = self
                .inner
                .config
                .config
                .merged()
                .get("providers")
                .and_then(Value::as_object)
                .is_some_and(|p| p.contains_key(provider));
            if !has_provider_config {
                return Err(format!(
                    "NoUsableCredentialError: provider `{provider}` has no usable active API credential (consumer OAuth is disabled without Antigravity attachment); choose another connected provider or configure an API key"
                ));
            }
        }

        if let Some(raw) = requested_key.map(str::trim).filter(|s| !s.is_empty()) {
            let norm = normalize_key_token(raw);
            if matches!(norm.as_str(), "auto" | "rotate" | "pool" | "balanced") {
                if !pool_rows.is_empty() || has_env {
                    let picked = balanced_healthy_key(
                        self.key_pool(),
                        provider,
                        &pool_rows,
                        has_env,
                        now_ms,
                    )
                    .ok_or_else(|| key_cooldown_error(self.key_pool(), provider, now_ms))?;
                    return Ok(Some(picked));
                }
                return Ok(None);
            }
            let is_harness_provider = self.harness_turn().is_some_and(|harness| {
                harness
                    .pool_health(now_ms)
                    .iter()
                    .any(|p| p.provider_id.eq_ignore_ascii_case(provider))
            });
            if is_harness_provider {
                return Err(format!(
                    "InvalidKeyError: provider `{provider}` manages isolated harness profile rotation automatically; omit `key` or pass `key=\"auto\"`"
                ));
            }
            if let Some(matched) = match_credential_key(provider, raw, &pool_rows, has_env)? {
                return Ok(Some(matched));
            }
        }

        if inherit_parent
            && let Some(pm) = parent_model
            && pm.provider_id == provider
            && let Some(cid) = pm.credential_id.as_deref().filter(|s| !s.is_empty())
        {
            let cid_exists = (cid == "env" && has_env) || pool_rows.iter().any(|r| r.id == cid);
            if cid_exists {
                let pool_id = (cid != "env").then_some(cid);
                if !self.key_pool().is_cooling(provider, pool_id, now_ms) {
                    return Ok(Some(cid.to_owned()));
                }
            }
            if let Some(alt) =
                balanced_healthy_key(self.key_pool(), provider, &pool_rows, has_env, now_ms)
            {
                return Ok(Some(alt));
            }
            return Err(key_cooldown_error(self.key_pool(), provider, now_ms));
        }

        let total_candidates = pool_rows.len() + usize::from(has_env);
        if total_candidates > 0 {
            let picked =
                balanced_healthy_key(self.key_pool(), provider, &pool_rows, has_env, now_ms)
                    .ok_or_else(|| key_cooldown_error(self.key_pool(), provider, now_ms))?;
            return Ok(Some(picked));
        }
        Ok(None)
    }

    pub(in crate::turn) fn all_cooling_llm_error(
        provider: &str,
        kind: escape_llm::FailureKind,
        retry_after_ms: u64,
    ) -> escape_llm::LlmError {
        escape_llm::LlmError::AllCooling {
            provider: provider.to_owned(),
            kind,
            retry_after_ms,
        }
    }
}

fn key_cooldown_error(pool: &escape_llm::KeyPool, provider: &str, now_ms: i64) -> String {
    let wait_secs = pool
        .entries(now_ms)
        .into_iter()
        .filter(|entry| entry.provider.eq_ignore_ascii_case(provider))
        .map(|entry| entry.until_ms.saturating_sub(now_ms))
        .min()
        .map(|ms| {
            u64::try_from(ms.max(1_000))
                .unwrap_or(1_000)
                .div_ceil(1_000)
        });
    match wait_secs {
        Some(secs) => format!(
            "KeyCooldownError: all credentials for provider `{provider}` are currently cooling down (retry in {secs}s); wait and continue the existing session, or choose another connected provider only if requested"
        ),
        None => format!(
            "KeyCooldownError: all credentials for provider `{provider}` are currently cooling down; wait and continue the existing session, or choose another connected provider only if requested"
        ),
    }
}

/// Extract the usable secret from a stored credential's tagged value.
///
/// OAuth rows carry a token under `access`/`access_token` (the `key` field is a
/// last-resort compatibility read); plain API keys live under `key`. Empty
/// strings are treated as absent so a blank row never shadows a usable one.
pub(in crate::turn) fn credential_value_key(value: &Value) -> Option<String> {
    let field = match value.get("type").and_then(Value::as_str) {
        Some("oauth") => value
            .get("access")
            .or_else(|| value.get("access_token"))
            .or_else(|| value.get("key")),
        _ => value
            .get("key")
            .or_else(|| value.get("access"))
            .or_else(|| value.get("access_token")),
    };
    field
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

fn pool_key_from_row_with_hook(
    provider: &str,
    row: escape_store::CredentialRow,
    has_hook: bool,
) -> Option<escape_llm::PoolKey> {
    if !has_hook
        && provider.eq_ignore_ascii_case("google")
        && row.value.get("type").and_then(Value::as_str) == Some("oauth")
    {
        // Consumer Antigravity OAuth tokens must never be sent
        // as `x-goog-api-key` to direct Gemini Developer API.
        return None;
    }
    let key = credential_value_key(&row.value)?;
    Some(escape_llm::PoolKey::new(Some(row.id), key))
}

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
