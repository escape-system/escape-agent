//! `ExternalAgentDriver` implementation for the Codex app-server.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use escape_llm::{Catalog, ModelInfo, ProviderInfo, ResolvedModel};
use escape_types::{ExternalAgentAvailability, ExternalAgentDescriptor, ExternalAgentStatus};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::super::super::catalog::{
    normalize_provider_model_id, provider_fallback_resolved_model, resolve_provider_catalog_model,
};
use super::super::super::error::{AcpError, Result};
use super::super::super::manager::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary,
    PendingPermissionSnapshot, PromptAttachment,
};
use super::super::driver::{ExternalAgentDriver, PrepareExternalSessionRequest};
use super::CodexAppServerDriver;
use super::rpc::write_frame;
use super::session::{codex_reattach_matches, session_summary, wait_for_turn};

#[async_trait]
impl ExternalAgentDriver for CodexAppServerDriver {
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
        ProviderInfo {
            id: self.descriptor.provider_id.clone(),
            canonical: Some("openai".to_owned()),
            name: self.descriptor.display_name.clone(),
            activation: escape_llm::Activation::Auto,
            package: self.descriptor.provider_id.clone(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            env: Vec::new(),
        }
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn has_signed_in_profile(&self) -> bool {
        self.signed_in.load(Ordering::Acquire)
    }

    fn runtime_label(&self) -> &'static str {
        "OpenAI Codex"
    }

    fn resolve_catalog_model(
        &self,
        base_catalog: &Catalog,
        reference: &str,
    ) -> Option<ResolvedModel> {
        resolve_provider_catalog_model(
            base_catalog,
            self.provider_info(),
            &self.models(),
            reference,
        )
    }

    fn fallback_resolved_model(&self, reference: &str) -> Option<ResolvedModel> {
        let suffix = reference
            .trim()
            .strip_prefix(self.provider_id())
            .and_then(|rest| rest.strip_prefix('/'))?;
        let (clean_id, variant) = normalize_provider_model_id(self.provider_id(), suffix);
        if clean_id.is_empty() {
            return None;
        }
        Some(provider_fallback_resolved_model(
            self.provider_info(),
            clean_id,
            variant,
        ))
    }

    fn mcp_bridge_attached(&self) -> bool {
        false
    }

    fn set_mcp_bridge(&self, _target: Option<AcpMcpBridgeTarget>) {}

    fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent> {
        self.events.subscribe()
    }

    async fn reemit_pending(&self, session_id: Option<&str>) -> usize {
        let snapshots: Vec<PendingPermissionSnapshot> = self
            .pending_permissions
            .lock()
            .await
            .values()
            .filter(|entry| session_id.is_none_or(|sid| entry.session_id == sid))
            .map(|entry| entry.snapshot.clone())
            .collect();
        let count = snapshots.len();
        for request in snapshots {
            let _ = self
                .events
                .send(AcpManagerEvent::PermissionRequested { request });
        }
        count
    }

    async fn status(&self) -> ExternalAgentStatus {
        let Some(binary) = self.resolve_binary() else {
            self.clear_discovered_state();
            let mut state = self.probe_state.lock().await;
            state.last_attempt = None;
            state.last_error = None;
            let mut st = ExternalAgentStatus::not_installed(self.descriptor.clone());
            st.can_refresh_usage = true;
            return st;
        };

        let probe_result = self.probe_if_stale().await;
        let signed_in = self.signed_in.load(Ordering::Acquire);
        let (availability, message) = match probe_result {
            Err(AcpError::RuntimeNotFound(msg)) => {
                (ExternalAgentAvailability::NotInstalled, Some(msg))
            }
            _ if signed_in => (ExternalAgentAvailability::Ready, None),
            Ok(()) | Err(AcpError::AuthRequired { .. }) => (
                ExternalAgentAvailability::AuthRequired,
                Some("Codex is installed; sign in with `codex login`, then connect.".to_owned()),
            ),
            Err(err) => (ExternalAgentAvailability::Error, Some(err.to_string())),
        };
        let managed = self
            .lifecycle
            .as_ref()
            .is_some_and(|lc| lc.has_managed_install(&self.descriptor.id));
        let managed_version = self
            .lifecycle
            .as_ref()
            .and_then(|lc| {
                lc.resolve_managed_binary(&self.descriptor.id, &self.descriptor.binary_names)
            })
            .and_then(|(_, ver)| ver);
        ExternalAgentStatus {
            descriptor: self.descriptor.clone(),
            availability,
            installed: !matches!(availability, ExternalAgentAvailability::NotInstalled),
            binary_path: Some(binary.display().to_string()),
            installed_version: managed_version,
            signed_in,
            active_profile_id: None,
            profile_count: 0,
            can_install: false,
            can_uninstall: managed,
            managed_install: managed,
            can_manage_profiles: false,
            can_refresh_usage: true,
            message,
            install: None,
            auth_flow: None,
            usage: None,
            profiles: Vec::new(),
        }
    }

    async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<AcpSessionSummary>> {
        let models = self.models();
        let sessions = self.sessions.lock().await;
        Ok(sessions
            .iter()
            .filter(|(_, session)| cwd.is_none_or(|dir| session.cwd == dir))
            .map(|(id, session)| session_summary(id, session, &models))
            .collect())
    }

    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        self.new_session_with_model(cwd, mode_id, system_append, policy, None, None)
            .await
    }

    async fn prepare_chat_session(
        &self,
        req: &PrepareExternalSessionRequest,
    ) -> Result<(AcpSessionSummary, bool)> {
        let abs = tokio::fs::canonicalize(&req.cwd)
            .await
            .unwrap_or_else(|_| req.cwd.clone());
        let append = req
            .system_append
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let (clean_model_id, inline_variant) =
            normalize_provider_model_id(self.provider_id(), &req.model_id);
        let effective_variant = req
            .variant
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
            .or(inline_variant);

        let existing_summary = if let Some(existing) = req
            .existing_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let session = self.sessions.lock().await.get(existing).cloned();
            if let Some(session) = session {
                if codex_reattach_matches(&session, &abs, append, &req.policy) {
                    Some(session_summary(existing, &session, &self.models()))
                } else {
                    let _ = self.close_session(existing).await;
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let (mut summary, created_fresh) = if let Some(found) = existing_summary {
            (found, false)
        } else {
            let model_opt = (!clean_model_id.is_empty()).then_some(clean_model_id);
            (
                self.new_session_with_model(
                    &req.cwd,
                    req.session_mode.as_deref(),
                    req.system_append.as_deref(),
                    req.policy.clone(),
                    model_opt,
                    effective_variant,
                )
                .await?,
                true,
            )
        };

        if !clean_model_id.is_empty() {
            summary = self
                .set_session_config(&summary.session_id, "model", clean_model_id)
                .await?;
        }
        if let Some(variant) = effective_variant {
            summary = self
                .set_session_config(&summary.session_id, "effort", variant)
                .await?;
        }
        Ok((summary, created_fresh))
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        _attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome> {
        let session = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown Codex thread '{session_id}'"))
            })?;
        self.last_turn_errors.lock().await.remove(session_id);
        let mut events = self.events.subscribe();
        let mut params = json!({
            "threadId": session_id,
            "input": [{ "type": "text", "text": text }],
        });
        if !session.model_id.is_empty() {
            params["model"] = json!(session.model_id);
        }
        if let Some(ref effort) = session.variant {
            params["effort"] = json!(effort);
        }
        let started = self.request("turn/start", params).await?;
        if let Some(turn_id) = started.pointer("/turn/id").and_then(Value::as_str)
            && let Some(entry) = self.sessions.lock().await.get_mut(session_id)
        {
            entry.active_turn = Some(turn_id.to_owned());
        }
        let outcome = wait_for_turn(session_id, &mut events, &self.last_turn_errors).await;
        if let Some(entry) = self.sessions.lock().await.get_mut(session_id) {
            entry.active_turn = None;
        }
        outcome
    }

    async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        let turn_id = self
            .sessions
            .lock()
            .await
            .get_mut(session_id)
            .and_then(|session| session.active_turn.take());
        let mut params = json!({ "threadId": session_id });
        if let Some(turn_id) = turn_id {
            params["turnId"] = json!(turn_id);
        }
        let _ = self.request("turn/interrupt", params).await;
        Ok(())
    }

    async fn close_session(&self, session_id: &str) -> Result<()> {
        self.sessions.lock().await.remove(session_id);
        self.pending_permissions
            .lock()
            .await
            .retain(|_, pending| pending.session_id != session_id);
        self.last_turn_errors.lock().await.remove(session_id);
        Ok(())
    }

    async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        let models = self.models();
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown Codex thread '{session_id}'"))
        })?;
        match config_id {
            "model" => value.trim().clone_into(&mut session.model_id),
            "effort" | "reasoning_effort" | "thought_level" | "thinking_level" => {
                let trimmed = value.trim();
                session.variant = (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default"))
                    .then(|| trimmed.to_owned());
            }
            _ => {}
        }
        Ok(session_summary(session_id, session, &models))
    }

    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        let models = self.models();
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown Codex thread '{session_id}'"))
        })?;
        mode_id.clone_into(&mut session.mode_id);
        Ok(session_summary(session_id, session, &models))
    }

    async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        let pending = self.pending_permissions.lock().await.remove(request_id);
        let Some(pending) = pending else {
            return Ok(());
        };
        let decision = if option_id == Some("allow_once") || option_id == Some("allow_always") {
            "accept"
        } else {
            "decline"
        };
        let live = self.live.lock().await;
        let Some(live) = live.as_ref() else {
            return Err(AcpError::Closed);
        };
        let frame = json!({
            "jsonrpc": "2.0",
            "id": pending.rpc_id,
            "result": { "decision": decision },
        });
        write_frame(&live.stdin, &frame).await?;
        let _ = self.events.send(AcpManagerEvent::PermissionResolved {
            request_id: request_id.to_owned(),
        });
        Ok(())
    }

    async fn reply_question(
        &self,
        _request_id: &str,
        _answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        Ok(())
    }

    async fn refresh_usage(&self) -> Result<escape_types::ExternalAgentUsageSnapshot> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        self.ensure_live(&cwd).await?;
        let raw = self
            .request(super::rpc::METHOD_RATE_LIMITS_READ, json!({}))
            .await?;
        Ok(super::usage::parse_codex_rate_limits(&raw))
    }

    async fn shutdown(&self) {
        self.sessions.lock().await.clear();
        self.pending_permissions.lock().await.clear();
        self.last_turn_errors.lock().await.clear();
        if let Some(live) = self.live.lock().await.take() {
            live.reader.abort();
            live.process.shutdown().await;
        }
        self.signed_in.store(false, Ordering::Release);
        let mut state = self.probe_state.lock().await;
        state.last_attempt = None;
        state.last_error = None;
    }
}
