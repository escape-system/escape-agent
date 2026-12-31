//! ACP model catalog queries, dynamic `configOptions` discovery, and chat session
//! model/thinking configuration for [`super::AntigravityAcpManager`].

use std::path::Path;
use std::sync::Arc;

use escape_llm::{Catalog, ModelInfo, ProviderInfo, ResolvedModel};
use serde_json::Value;

use super::super::catalog::{
    acp_catalog_models, acp_provider_info, canonical_acp_model_alias, normalize_acp_model_id,
    overlay_acp_catalog, parse_acp_config_models, resolve_acp_catalog_model,
    select_acp_model_configs,
};
use super::super::error::{AcpError, Result};
use super::super::session::DEFAULT_REQUEST_TIMEOUT;
use super::AntigravityAcpManager;
use super::types::{AcpSessionPolicy, AcpSessionSummary};

impl AntigravityAcpManager {
    /// Returns `true` when at least one isolated profile in the ACP pool has a
    /// stored OAuth credential or ready API key.
    #[must_use]
    pub fn has_signed_in_profile(&self) -> bool {
        self.list_profiles().iter().any(|snap| snap.signed_in)
    }

    /// Returns metadata for the `"antigravity-acp"` catalog provider.
    #[must_use]
    pub fn acp_provider_info(&self) -> ProviderInfo {
        acp_provider_info()
    }

    /// Returns merged built-in and dynamically discovered ACP [`ModelInfo`] entries.
    #[must_use]
    pub fn acp_model_infos(&self) -> Vec<ModelInfo> {
        let discovered = self
            .discovered_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        acp_catalog_models(&discovered)
    }

    /// Records model metadata advertised by a live ACP `session/new` or
    /// `session/set_config_option` response.
    pub fn record_discovered_config_options(&self, config_options: &[Value]) {
        let parsed = parse_acp_config_models(config_options);
        if parsed.is_empty() {
            return;
        }
        let mut guard = self
            .discovered_models
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = parsed;
    }

    /// Inserts or refreshes `"antigravity-acp"` provider & models into `catalog`.
    pub fn overlay_catalog(&self, catalog: &mut Catalog) {
        let discovered = self
            .discovered_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        overlay_acp_catalog(catalog, &discovered);
    }

    /// Resolves `"antigravity-acp/<model>[#variant]"` against `base_catalog` + ACP catalog.
    #[must_use]
    pub fn resolve_catalog_model(
        &self,
        base_catalog: &Catalog,
        reference: &str,
    ) -> Option<ResolvedModel> {
        let discovered = self
            .discovered_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        resolve_acp_catalog_model(base_catalog, &discovered, reference)
    }

    /// Explicitly sets `session/set_model` when the agent supports it.
    pub async fn set_session_model(&self, session_id: &str, model_id: &str) -> Result<()> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let _ = client
            .set_model(session_id, model_id, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Ensures a usable ACP session rooted at `cwd`, records discovered models,
    /// and applies the requested model & thinking variant configuration.
    pub async fn prepare_chat_session(
        &self,
        cwd: &Path,
        existing_acp_session_id: Option<&str>,
        session_mode: Option<&str>,
        model_id: &str,
        variant: Option<&str>,
        system_append: Option<&str>,
    ) -> Result<(AcpSessionSummary, bool)> {
        self.prepare_chat_session_with_policy(
            cwd,
            existing_acp_session_id,
            session_mode,
            model_id,
            variant,
            system_append,
            AcpSessionPolicy::default(),
        )
        .await
    }

    /// Ensures a usable ACP session rooted at `cwd` matching `system_append` and `policy`.
    ///
    /// When `system_append` or `policy` (e.g. Complex Mode flags / direct-tool restrictions)
    /// changed since the previous turn, closes the stale ACP session and opens a fresh one so
    /// `_meta.antigravity.systemPrompt.append` and `mcpServers` reflect the new policy cleanly.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_chat_session_with_policy(
        &self,
        cwd: &Path,
        existing_acp_session_id: Option<&str>,
        session_mode: Option<&str>,
        model_id: &str,
        variant: Option<&str>,
        system_append: Option<&str>,
        mut policy: AcpSessionPolicy,
    ) -> Result<(AcpSessionSummary, bool)> {
        let abs_cwd = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        let normalized_append = system_append.map(str::trim).filter(|text| !text.is_empty());
        let profile = self.profile();
        let expected_agent_hash = profile.custom_agent_hash();
        let profile_for_hash = profile.clone();
        let expected_for_task = expected_agent_hash.clone();
        let agent_config_changed = tokio::task::spawn_blocking(move || {
            let file_hash = profile_for_hash.custom_agent_file_hash();
            let recorded_hash = profile_for_hash.recorded_custom_agent_hash();
            match (file_hash.as_deref(), recorded_hash.as_deref()) {
                (Some(actual), _) if actual != expected_for_task.as_str() => true,
                (_, Some(recorded)) if recorded != expected_for_task.as_str() => true,
                (None, Some(_)) => true,
                _ => false,
            }
        })
        .await
        .unwrap_or(true);
        let agent_component = format!("agent={}", profile.custom_agent_signature());
        policy.policy_key = Some(match policy.policy_key.take() {
            Some(existing) if !existing.trim().is_empty() => {
                if existing == agent_component || existing.ends_with(&format!("|{agent_component}"))
                {
                    existing
                } else {
                    format!("{existing}|{agent_component}")
                }
            }
            _ => agent_component,
        });
        // Connect first so a crashed/restarted child invalidates stale in-memory session handles.
        self.ensure_connected(&abs_cwd).await?;
        let existing_acp_session_id = if agent_config_changed {
            None
        } else {
            existing_acp_session_id
        };

        let requested_mode = session_mode.unwrap_or("default");
        let existing_summary = if let Some(sid) = existing_acp_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let entry_opt = self.shared.sessions.read().await.get(sid).cloned();
            if let Some(entry) = entry_opt {
                let policy_matches = entry.system_prompt_append.as_deref() == normalized_append
                    && entry.policy == policy;
                if !entry.broken && entry.cwd == abs_cwd && policy_matches {
                    Some(entry.summary(sid))
                } else {
                    let _ = self.close_session(sid).await;
                    None
                }
            } else {
                self.try_reattach_session(&abs_cwd, sid, requested_mode, normalized_append, &policy)
                    .await
            }
        } else {
            None
        };

        let (mut summary, created_fresh) = if let Some(found) = existing_summary {
            (found, false)
        } else {
            (
                self.new_session_with_policy(&abs_cwd, session_mode, normalized_append, policy)
                    .await?,
                true,
            )
        };

        self.record_discovered_config_options(&summary.config_options);

        let changes = select_acp_model_configs(&summary.config_options, model_id, variant);
        if changes.is_empty() {
            let model_opt = summary.config_options.iter().find(|opt| {
                opt.get("id").and_then(Value::as_str) == Some("model")
                    || opt.get("category").and_then(Value::as_str) == Some("model")
            });
            let (raw_clean_id, _) = normalize_acp_model_id(model_id);
            let clean_id = canonical_acp_model_alias(raw_clean_id);
            let already_on_model = model_opt.is_some_and(|opt| {
                opt.get("currentValue")
                    .and_then(Value::as_str)
                    .is_some_and(|cur| {
                        cur == clean_id
                            || cur.starts_with(&format!("{clean_id}-"))
                            || cur == raw_clean_id
                            || cur.starts_with(&format!("{raw_clean_id}-"))
                    })
            });
            if !already_on_model {
                if model_opt.is_some() {
                    tracing::warn!(
                        session_id = %summary.session_id,
                        requested_model = model_id,
                        "requested ACP model did not match runtime configOptions; falling back to session/set_model"
                    );
                }
                if let Err(err) = self.set_session_model(&summary.session_id, &clean_id).await {
                    tracing::debug!(error = %err, model = %clean_id, "session/set_model skipped");
                }
            }
        } else {
            for (config_id, value) in changes {
                match self
                    .set_session_config(&summary.session_id, &config_id, &value)
                    .await
                {
                    Ok(updated) => summary = updated,
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            session_id = %summary.session_id,
                            config_id = %config_id,
                            value = %value,
                            "failed to apply ACP session config option"
                        );
                    }
                }
            }
            self.record_discovered_config_options(&summary.config_options);
        }

        Ok((summary, created_fresh))
    }
}
