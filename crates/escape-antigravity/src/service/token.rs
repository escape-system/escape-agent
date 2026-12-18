//! Access-token acquisition: cache lookup, refresh + durable persist, project resolution.

use super::sync::lock_accounts;
use super::types::{ActiveCredentials, CachedAccessToken};
use super::{AntigravityService, now_ms};
use crate::accounts::{ModelFamily, SelectedAccount};
use crate::auth::{
    OAuthAuthDetails, RefreshParts, access_token_expired, format_refresh_parts, parse_refresh_parts,
};
use crate::constants::{ANTIGRAVITY_METHOD_ID, HeaderStyle};
use crate::error::{AntigravityError, Result};
use crate::project::ensure_project_context;
use crate::storage::{AccountMetadataV4, account_token_hash};
use escape_store::CredentialPatch;
use serde_json::{Value, json};
use std::time::Duration;

impl AntigravityService {
    /// Ensure an account at `index` has a valid access token and effective project ID.
    pub async fn credentials_for_account(
        &self,
        index: usize,
        force_refresh: bool,
    ) -> Result<ActiveCredentials> {
        let hash = {
            let mgr = lock_accounts(&self.inner.accounts)?;
            mgr.accounts()
                .get(index)
                .map(|a| a.token_hash.clone())
                .ok_or_else(|| {
                    AntigravityError::NoAccounts(format!("account index {index} not found"))
                })?
        };
        self.credentials_for_account_by_hash(&hash, force_refresh)
            .await
    }

    /// Ensure the account identified by stable `account_hash` has a valid access token
    /// and effective project ID, safe across concurrent `remove_account` mutations.
    pub async fn credentials_for_account_by_hash(
        &self,
        account_hash: &str,
        force_refresh: bool,
    ) -> Result<ActiveCredentials> {
        let now = now_ms();
        let (mut acct, packed_refresh) = {
            let mgr = lock_accounts(&self.inner.accounts)?;
            let idx = mgr.find_index_by_hash(account_hash).ok_or_else(|| {
                AntigravityError::NoAccounts(format!("account `{account_hash}` not found"))
            })?;
            let a = mgr.accounts()[idx].clone();
            let packed = format_refresh_parts(&RefreshParts {
                refresh_token: a.refresh_token.clone(),
                project_id: a.project_id.clone(),
                managed_project_id: a.managed_project_id.clone(),
            });
            (a, packed)
        };

        let cached = if force_refresh {
            None
        } else {
            self.inner
                .token_cache
                .lock()
                .ok()
                .and_then(|tc| tc.get(&acct.token_hash).cloned())
        };

        let auth_details = OAuthAuthDetails {
            refresh: packed_refresh.clone(),
            access: cached.as_ref().map(|c| c.access.clone()),
            expires: cached.as_ref().map(|c| c.expires),
        };

        let access_token = if access_token_expired(&auth_details, now) {
            self.refresh_and_persist_token(&mut acct, &packed_refresh, &auth_details, now)
                .await?
        } else {
            cached.map(|c| c.access).unwrap_or_default()
        };

        let project_id = self
            .resolve_project_for_account(&acct, &access_token)
            .await?;

        let (account_index, fresh_acct) = {
            let mgr = lock_accounts(&self.inner.accounts)?;
            if let Some(idx) = mgr.find_index_by_hash(&acct.token_hash) {
                (idx, mgr.accounts()[idx].clone())
            } else {
                (0, acct)
            }
        };

        Ok(ActiveCredentials {
            account_index,
            account_hash: fresh_acct.token_hash.clone(),
            access_token,
            project_id,
            account: fresh_acct,
        })
    }

    async fn refresh_and_persist_token(
        &self,
        acct: &mut AccountMetadataV4,
        packed_refresh: &str,
        auth_details: &OAuthAuthDetails,
        now: i64,
    ) -> Result<String> {
        let old_hash = acct.token_hash.clone();
        let refreshed = match self
            .inner
            .refresh_coord
            .refresh_access_token(
                &self.inner.http,
                &self.inner.endpoints.oauth_token_url,
                auth_details,
                now,
            )
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if matches!(err, AntigravityError::TokenRefresh { revoked: true, .. })
                    && let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
                    && let Some(idx) = mgr.find_index_by_hash(&old_hash)
                {
                    let _ = mgr.mark_revoked(idx);
                }
                tracing::warn!(
                    account_hash = %old_hash,
                    revoked = matches!(err, AntigravityError::TokenRefresh { revoked: true, .. }),
                    error = %err,
                    "antigravity: access token refresh failed"
                );
                return Err(err);
            }
        };

        let new_hash = account_token_hash(&refreshed.refresh_token);
        if let Ok(mut tc) = self.inner.token_cache.lock() {
            if new_hash != old_hash {
                tc.remove(&old_hash);
            }
            tc.insert(
                new_hash.clone(),
                CachedAccessToken {
                    access: refreshed.access.clone(),
                    expires: refreshed.expires,
                },
            );
        }

        let (target_store_id, refresh_val) = if let Some(ref rotated) = refreshed.rotated_refresh {
            let new_parts = parse_refresh_parts(rotated);
            let mut mgr = lock_accounts(&self.inner.accounts)?;
            let sid = if let Some(idx) = mgr.find_index_by_hash(&old_hash) {
                mgr.apply_token_rotation(idx, new_parts.refresh_token.clone())?
            } else {
                acct.store_credential_id.clone()
            };
            acct.refresh_token = new_parts.refresh_token;
            acct.token_hash = new_hash;
            acct.revoked = false;
            (sid, rotated.clone())
        } else {
            (acct.store_credential_id.clone(), packed_refresh.to_owned())
        };

        if let (Some(store), Some(cid)) = (&self.inner.store, target_store_id) {
            self.persist_refreshed_store_credential(
                store,
                &cid,
                acct.email.as_deref(),
                &refresh_val,
                &refreshed.access,
                refreshed.expires,
            )
            .await?;
        }

        Ok(refreshed.access)
    }

    async fn persist_refreshed_store_credential(
        &self,
        store: &std::sync::Arc<escape_store::Store>,
        cid: &str,
        email: Option<&str>,
        refresh_val: &str,
        access: &str,
        expires: i64,
    ) -> Result<()> {
        let value = json!({
            "type": "oauth",
            "methodID": ANTIGRAVITY_METHOD_ID,
            "refresh": refresh_val,
            "access": access,
            "expires": expires,
            "metadata": self.preserved_credential_metadata(cid, email).await,
        });
        // The refresh token grant already rotated upstream state, so the durable write
        // must land: retry once, then surface the failure instead of losing it.
        let mut last_err = None;
        for attempt in 0..2 {
            match store
                .update_credential(
                    cid,
                    CredentialPatch {
                        label: None,
                        value: Some(value.clone()),
                        active: None,
                    },
                )
                .await
            {
                Ok(Some(_)) => {
                    last_err = None;
                    break;
                }
                Ok(None) => {
                    last_err = Some(AntigravityError::Storage(format!(
                        "credential `{cid}` vanished while persisting refreshed token"
                    )));
                }
                Err(err) => last_err = Some(AntigravityError::Store(err)),
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if let Some(err) = last_err {
            tracing::error!(
                credential = %cid,
                error = %err,
                "antigravity: failed to persist refreshed OAuth token; credential row is stale"
            );
            return Err(err);
        }
        Ok(())
    }

    /// Load the `metadata` object already stored on `credential_id` so a token refresh
    /// keeps `email` / `projectId` / `managedProjectId` instead of replacing the value.
    async fn preserved_credential_metadata(
        &self,
        credential_id: &str,
        store_email: Option<&str>,
    ) -> Value {
        let stored = match &self.inner.store {
            Some(store) => store
                .get_credential(credential_id)
                .await
                .ok()
                .flatten()
                .and_then(|row| row.pointer("/value/metadata").cloned()),
            None => None,
        };
        let mut meta = match stored {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        // Backfill email from the pool when the row predates metadata sync.
        let has_email = meta
            .get("email")
            .and_then(Value::as_str)
            .is_some_and(|e| !e.trim().is_empty());
        if !has_email && let Some(email) = store_email {
            meta.insert("email".to_owned(), json!(email));
        }
        Value::Object(meta)
    }

    async fn resolve_project_for_account(
        &self,
        acct: &AccountMetadataV4,
        access_token: &str,
    ) -> Result<String> {
        if let Some(ref explicit) = acct.project_id {
            return Ok(explicit.clone());
        }
        if let Some(ref managed) = acct.managed_project_id {
            return Ok(managed.clone());
        }
        let ctx = ensure_project_context(
            &self.inner.http,
            &self.inner.endpoints,
            &self.inner.version,
            access_token,
            None,
            true,
        )
        .await?;
        // `loadCodeAssist` also reports the account's subscription tier; persist both so
        // `list_accounts_status()[i].tier` and later quota refreshes can use them.
        if let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
            && let Some(index) = mgr
                .accounts()
                .iter()
                .position(|a| a.token_hash == acct.token_hash)
        {
            let _ = mgr.cache_project_context(
                index,
                ctx.managed_project_id.clone(),
                ctx.current_tier_id.clone(),
            );
        }
        Ok(ctx.effective_project_id)
    }

    /// Acquire credentials for any usable account (used by control-plane calls such as `google_search`).
    pub async fn acquire_any_token_for_control_plane(&self) -> Result<ActiveCredentials> {
        let now = now_ms();
        let selected: Option<SelectedAccount> = {
            let mut mgr = lock_accounts(&self.inner.accounts)?;
            mgr.select_for_request(
                ModelFamily::Gemini,
                HeaderStyle::Antigravity,
                "gemini-2.5-flash",
                now,
                &[],
            )
        };
        if let Some(sel) = selected {
            return self
                .credentials_for_account_by_hash(&sel.account.token_hash, false)
                .await;
        }
        // Fallback: try the first non-disabled, non-revoked, non-verification-locked account
        // if all accounts are temporarily throttled. Never bypass disabled/revoked/ToS locks.
        let fallback_hash = {
            let mgr = lock_accounts(&self.inner.accounts)?;
            mgr.accounts()
                .iter()
                .find(|a| a.enabled && !a.revoked && !a.verification_required)
                .map(|a| a.token_hash.clone())
        };
        if let Some(hash) = fallback_hash {
            return self.credentials_for_account_by_hash(&hash, false).await;
        }
        Err(AntigravityError::NoAccounts(
            "no Google Antigravity account authenticated; run `escape-agent auth login`".to_owned(),
        ))
    }

    /// Refresh every enabled account whose access token expires within `buffer_ms`.
    ///
    /// Failures are collected per account so one revoked or unreachable account cannot
    /// stop the sweep; the first error is returned only when every attempt failed.
    pub async fn proactive_refresh_tokens(&self, buffer_ms: i64) -> Result<usize> {
        let now = now_ms();
        let hashes: Vec<String> = {
            let mgr = lock_accounts(&self.inner.accounts)?;
            mgr.accounts()
                .iter()
                .filter(|a| a.enabled && !a.revoked && !a.verification_required)
                .map(|a| a.token_hash.clone())
                .collect()
        };

        let mut refreshed = 0;
        let mut first_err: Option<AntigravityError> = None;
        for hash in hashes {
            let needs_refresh = {
                let mgr = match lock_accounts(&self.inner.accounts) {
                    Ok(m) => m,
                    Err(err) => {
                        first_err.get_or_insert(err);
                        continue;
                    }
                };
                if mgr.find_index_by_hash(&hash).is_none() {
                    continue;
                }
                let cached = self
                    .inner
                    .token_cache
                    .lock()
                    .ok()
                    .and_then(|tc| tc.get(&hash).cloned());
                match cached {
                    Some(token) => token.expires <= now + buffer_ms,
                    None => true,
                }
            };
            if !needs_refresh {
                continue;
            }
            match self.credentials_for_account_by_hash(&hash, true).await {
                Ok(_) => refreshed += 1,
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }

        if refreshed == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }
        Ok(refreshed)
    }
}
