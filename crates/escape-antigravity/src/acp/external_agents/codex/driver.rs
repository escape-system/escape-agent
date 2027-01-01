//! `ExternalAgentDriver` implementation for the Codex app-server.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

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
    PromptAttachment,
};
use super::super::driver::{ExternalAgentDriver, PrepareExternalSessionRequest};
use super::rpc::write_frame;
use super::{CodexAppServerDriver, CodexSession};

const TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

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

    async fn reemit_pending(&self, _session_id: Option<&str>) -> usize {
        0
    }

    async fn status(&self) -> ExternalAgentStatus {
        let binary = self.resolve_binary();
        let installed = binary.is_some();
        let signed_in = self.signed_in.load(Ordering::Acquire);
        let (availability, message) = if !installed {
            (
                ExternalAgentAvailability::NotInstalled,
                self.descriptor.install_hint.clone(),
            )
        } else if signed_in {
            (ExternalAgentAvailability::Ready, None)
        } else {
            (
                ExternalAgentAvailability::AuthRequired,
                Some("Codex is installed; sign in with `codex login`, then connect.".to_owned()),
            )
        };
        ExternalAgentStatus {
            descriptor: self.descriptor.clone(),
            availability,
            installed,
            binary_path: binary.map(|path| path.display().to_string()),
            installed_version: None,
            signed_in,
            active_profile_id: None,
            profile_count: 0,
            can_install: false,
            can_manage_profiles: false,
            can_refresh_usage: false,
            message,
        }
    }

    async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<AcpSessionSummary>> {
        let sessions = self.sessions.lock().await;
        Ok(sessions
            .iter()
            .filter(|(_, session)| cwd.is_none_or(|dir| session.cwd == dir))
            .map(|(id, session)| session_summary(id, session))
            .collect())
    }

    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        let abs = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        self.ensure_live(&abs).await?;
        let append = system_append
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let mut params = json!({
            "cwd": abs,
            "approvalPolicy": "on-request",
        });
        if let Some(ref instructions) = append {
            params["developerInstructions"] = json!(instructions);
        }
        if policy.restrict_direct_tools {
            params["sandbox"] = json!("read-only");
        }
        let result = self.request("thread/start", params).await?;
        let session_id = result
            .pointer("/thread/id")
            .or_else(|| result.get("threadId"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AcpError::Protocol("codex thread/start returned no thread id".to_owned())
            })?
            .to_owned();
        let mode = mode_id.unwrap_or("default").to_owned();
        let session = CodexSession {
            cwd: abs,
            mode_id: mode,
            model_id: String::new(),
            system_append: append,
            policy,
            active_turn: None,
        };
        let summary = session_summary(&session_id, &session);
        self.sessions.lock().await.insert(session_id, session);
        Ok(summary)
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
        if let Some(existing) = req
            .existing_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let session = self.sessions.lock().await.get(existing).cloned();
            if let Some(session) = session {
                if codex_reattach_matches(&session, &abs, append, &req.policy) {
                    return Ok((session_summary(existing, &session), false));
                }
                self.sessions.lock().await.remove(existing);
            }
        }
        let summary = self
            .new_session(
                &req.cwd,
                req.session_mode.as_deref(),
                req.system_append.as_deref(),
                req.policy.clone(),
            )
            .await?;
        if !req.model_id.trim().is_empty() {
            let _ = self
                .set_session_config(&summary.session_id, "model", req.model_id.trim())
                .await;
        }
        Ok((summary, true))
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
        let mut events = self.events.subscribe();
        let mut params = json!({
            "threadId": session_id,
            "input": [{ "type": "text", "text": text }],
        });
        if !session.model_id.is_empty() {
            params["model"] = json!(session.model_id);
        }
        let started = self.request("turn/start", params).await?;
        if let Some(turn_id) = started.pointer("/turn/id").and_then(Value::as_str)
            && let Some(entry) = self.sessions.lock().await.get_mut(session_id)
        {
            entry.active_turn = Some(turn_id.to_owned());
        }
        let outcome = wait_for_turn(session_id, &mut events).await;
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
            .get(session_id)
            .and_then(|session| session.active_turn.clone());
        let mut params = json!({ "threadId": session_id });
        if let Some(turn_id) = turn_id {
            params["turnId"] = json!(turn_id);
        }
        let _ = self.request("turn/interrupt", params).await;
        Ok(())
    }

    async fn close_session(&self, session_id: &str) -> Result<()> {
        self.sessions.lock().await.remove(session_id);
        Ok(())
    }

    async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown Codex thread '{session_id}'"))
        })?;
        if config_id == "model" {
            value.clone_into(&mut session.model_id);
        }
        Ok(session_summary(session_id, session))
    }

    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown Codex thread '{session_id}'"))
        })?;
        mode_id.clone_into(&mut session.mode_id);
        Ok(session_summary(session_id, session))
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
        let _ = pending.session_id;
        Ok(())
    }

    async fn reply_question(
        &self,
        _request_id: &str,
        _answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        Ok(())
    }

    async fn shutdown(&self) {
        self.sessions.lock().await.clear();
        self.pending_permissions.lock().await.clear();
        if let Some(live) = self.live.lock().await.take() {
            live.reader.abort();
            live.process.shutdown().await;
        }
        self.signed_in.store(false, Ordering::Release);
    }
}

fn codex_reattach_matches(
    session: &CodexSession,
    cwd: &std::path::Path,
    append: Option<&str>,
    policy: &AcpSessionPolicy,
) -> bool {
    session.cwd == cwd && session.system_append.as_deref() == append && session.policy == *policy
}

fn session_summary(session_id: &str, session: &CodexSession) -> AcpSessionSummary {
    AcpSessionSummary {
        session_id: session_id.to_owned(),
        cwd: session.cwd.clone(),
        mode_id: session.mode_id.clone(),
        config_options: Vec::new(),
        broken: false,
        system_prompt_appended: session.system_append.is_some(),
    }
}

async fn wait_for_turn(
    session_id: &str,
    events: &mut broadcast::Receiver<AcpManagerEvent>,
) -> Result<AcpPromptOutcome> {
    let deadline = tokio::time::Instant::now() + TURN_IDLE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AcpError::Timeout(TURN_IDLE_TIMEOUT));
        }
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(AcpManagerEvent::TurnCompleted {
                session_id: done,
                stop_reason,
            })) if done == session_id => {
                return Ok(AcpPromptOutcome {
                    session_id: session_id.to_owned(),
                    stop_reason,
                    recovered_from_broken: false,
                    failure: None,
                    rotated_to_profile: None,
                });
            }
            Ok(Ok(_) | Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) => return Err(AcpError::Closed),
            Err(_) => return Err(AcpError::Timeout(TURN_IDLE_TIMEOUT)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn session() -> CodexSession {
        CodexSession {
            cwd: PathBuf::from("/workspace"),
            mode_id: "default".to_owned(),
            model_id: String::new(),
            system_append: Some("stay".to_owned()),
            policy: AcpSessionPolicy::default(),
            active_turn: None,
        }
    }

    #[test]
    fn reattach_requires_matching_cwd_append_and_policy() {
        let session = session();
        assert!(codex_reattach_matches(
            &session,
            PathBuf::from("/workspace").as_path(),
            Some("stay"),
            &AcpSessionPolicy::default(),
        ));
        assert!(!codex_reattach_matches(
            &session,
            PathBuf::from("/other").as_path(),
            Some("stay"),
            &AcpSessionPolicy::default(),
        ));
        assert!(!codex_reattach_matches(
            &session,
            PathBuf::from("/workspace").as_path(),
            Some("changed"),
            &AcpSessionPolicy::default(),
        ));
        let policy = AcpSessionPolicy {
            restrict_direct_tools: true,
            ..AcpSessionPolicy::default()
        };
        assert!(!codex_reattach_matches(
            &session,
            PathBuf::from("/workspace").as_path(),
            Some("stay"),
            &policy,
        ));
    }
}
