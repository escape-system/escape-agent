//! [`ExternalAgentDriver`] adapter wrapping [`AntigravityAcpManager`] without
//! altering any `agy acp` lifecycle, multi-profile pool, or quota semantics.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use escape_llm::{Catalog, ModelInfo, ProviderInfo, ResolvedModel};
use escape_tools::key_health::KeyHealthProvider;
use escape_types::{ANTIGRAVITY_ACP_PROVIDER_ID, ExternalAgentDescriptor, ExternalAgentStatus};
use tokio::sync::broadcast;

use super::super::catalog::{fallback_resolved_model, normalize_acp_model_id};
use super::super::error::Result;
use super::super::manager::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary,
    AntigravityAcpManager, PromptAttachment,
};
use super::driver::{ExternalAgentDriver, PrepareExternalSessionRequest};
use super::registry::{builtin_external_agents, probe_antigravity_from_manager};

const ANTIGRAVITY_RUNTIME_LABEL: &str = "Antigravity ACP";
const ANTIGRAVITY_POLICY_PROMPT_NOTES: &str = "Antigravity ACP runs the official `agy` binary with the custom harness profile (`excludeDefaultComponents: true`); vendor built-in tools are disabled so tool calls execute through the `escape-agent` MCP bridge.";

/// Driver wrapper exposing [`AntigravityAcpManager`] through the common
/// [`ExternalAgentDriver`] contract.
#[derive(Debug)]
pub struct AntigravityDriver {
    descriptor: ExternalAgentDescriptor,
    manager: Arc<AntigravityAcpManager>,
}

impl AntigravityDriver {
    /// Wraps `manager` with its canonical built-in [`ExternalAgentDescriptor`].
    #[must_use]
    pub fn new(manager: Arc<AntigravityAcpManager>) -> Self {
        let descriptor = builtin_external_agents()
            .into_iter()
            .find(|desc| desc.id == ANTIGRAVITY_ACP_PROVIDER_ID)
            .expect("antigravity-acp descriptor is built in");
        Self {
            descriptor,
            manager,
        }
    }

    /// Wraps `manager` with an explicit descriptor override.
    #[must_use]
    pub fn with_descriptor(
        descriptor: ExternalAgentDescriptor,
        manager: Arc<AntigravityAcpManager>,
    ) -> Self {
        Self {
            descriptor,
            manager,
        }
    }

    /// Accesses the underlying [`AntigravityAcpManager`] for Antigravity-specific
    /// control-plane operations (managed install, isolated profiles, quota refresh).
    #[must_use]
    pub fn manager(&self) -> &Arc<AntigravityAcpManager> {
        &self.manager
    }
}

#[async_trait]
impl ExternalAgentDriver for AntigravityDriver {
    fn id(&self) -> &str {
        &self.descriptor.id
    }

    fn provider_id(&self) -> &str {
        &self.descriptor.provider_id
    }

    fn descriptor(&self) -> &ExternalAgentDescriptor {
        &self.descriptor
    }

    fn provider_info(&self) -> ProviderInfo {
        self.manager.acp_provider_info()
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.manager.acp_model_infos()
    }

    fn has_signed_in_profile(&self) -> bool {
        self.manager.has_signed_in_profile()
    }

    fn max_turn_attempts(&self) -> usize {
        self.manager.list_profiles().len().max(1)
    }

    fn runtime_label(&self) -> &str {
        ANTIGRAVITY_RUNTIME_LABEL
    }

    fn policy_prompt_notes(&self) -> Option<String> {
        Some(ANTIGRAVITY_POLICY_PROMPT_NOTES.to_owned())
    }

    fn resolve_catalog_model(
        &self,
        base_catalog: &Catalog,
        reference: &str,
    ) -> Option<ResolvedModel> {
        self.manager.resolve_catalog_model(base_catalog, reference)
    }

    fn fallback_resolved_model(&self, reference: &str) -> Option<ResolvedModel> {
        let trimmed = reference.trim();
        let suffix = trimmed
            .strip_prefix(self.provider_id())
            .and_then(|rest| rest.strip_prefix('/'))?;
        let (clean_id, variant) = normalize_acp_model_id(suffix);
        if clean_id.is_empty() {
            return None;
        }
        Some(fallback_resolved_model(clean_id, variant))
    }

    fn pool_health(&self, now_ms: i64) -> Option<KeyHealthProvider> {
        Some(self.manager.pool_health_provider(now_ms))
    }

    fn mcp_bridge_attached(&self) -> bool {
        self.manager
            .mcp_bridge()
            .is_some_and(|target| target.bridge_file.is_some() || target.server_url.is_some())
    }

    fn set_mcp_bridge(&self, target: Option<AcpMcpBridgeTarget>) {
        match target {
            Some(bridge) => self.manager.set_mcp_bridge(bridge),
            None => self.manager.clear_mcp_bridge(),
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent> {
        self.manager.subscribe()
    }

    async fn reemit_pending(&self, session_id: Option<&str>) -> usize {
        self.manager.reemit_pending(session_id).await
    }

    async fn status(&self) -> ExternalAgentStatus {
        probe_antigravity_from_manager(self.descriptor.clone(), &self.manager).await
    }

    async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<AcpSessionSummary>> {
        let active_summaries = self.manager.list_active_sessions().await;
        let entries = self.manager.list_sessions(cwd).await?;
        let mut by_id: BTreeMap<String, AcpSessionSummary> = active_summaries
            .into_iter()
            .map(|summary| (summary.session_id.clone(), summary))
            .collect();
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(existing) = by_id.remove(&entry.session_id) {
                out.push(existing);
            } else {
                out.push(AcpSessionSummary {
                    session_id: entry.session_id,
                    cwd: entry.cwd.into(),
                    mode_id: "default".to_owned(),
                    config_options: Vec::new(),
                    broken: false,
                    system_prompt_appended: false,
                });
            }
        }
        Ok(out)
    }

    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        self.manager
            .new_session_with_policy(cwd, mode_id, system_append, policy)
            .await
    }

    async fn prepare_chat_session(
        &self,
        req: &PrepareExternalSessionRequest,
    ) -> Result<(AcpSessionSummary, bool)> {
        self.manager
            .prepare_chat_session_with_policy(
                &req.cwd,
                req.existing_session_id.as_deref(),
                req.session_mode.as_deref(),
                &req.model_id,
                req.variant.as_deref(),
                req.system_append.as_deref(),
                req.policy.clone(),
            )
            .await
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome> {
        self.manager
            .send_prompt(session_id, text, attachments)
            .await
    }

    async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        self.manager.cancel_prompt(session_id).await
    }

    async fn close_session(&self, session_id: &str) -> Result<()> {
        self.manager.close_session(session_id).await
    }

    async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        self.manager
            .set_session_config(session_id, config_id, value)
            .await
    }

    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        self.manager.set_session_mode(session_id, mode_id).await
    }

    async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        self.manager.reply_permission(request_id, option_id).await
    }

    async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        self.manager.reply_question(request_id, answers).await
    }

    async fn shutdown(&self) {
        self.manager.shutdown().await;
    }
}
