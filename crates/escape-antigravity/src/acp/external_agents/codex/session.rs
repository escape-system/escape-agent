//! Session helpers for the Codex app-server driver.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use escape_llm::ModelInfo;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, broadcast};

use super::super::driver::ExternalAgentDriver;
use super::{CodexAppServerDriver, CodexSession};
use crate::acp::error::{AcpError, Result};
use crate::acp::manager::{AcpManagerEvent, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary};
use crate::acp::outcome::TurnOutcomeClassification;

pub(super) const TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

impl CodexAppServerDriver {
    pub(super) async fn new_session_with_model(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
        model: Option<&str>,
        variant: Option<&str>,
    ) -> Result<AcpSessionSummary> {
        let abs = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        self.ensure_live(&abs).await?;
        let mode = mode_id.unwrap_or("default").to_owned();
        let append = system_append
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let selected_model = model.map(str::trim).unwrap_or_default().to_owned();
        let mut params = json!({
            "cwd": abs,
            "approvalPolicy": approval_policy_for_mode(&mode, &policy),
        });
        if let Some(ref instructions) = append {
            params["developerInstructions"] = json!(instructions);
        }
        if policy.restrict_direct_tools {
            params["sandbox"] = json!("read-only");
        }
        if !selected_model.is_empty() {
            params["model"] = json!(selected_model);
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
        let session = CodexSession {
            cwd: abs,
            mode_id: mode,
            model_id: selected_model,
            variant: variant
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            system_append: append,
            policy,
            active_turn: None,
        };
        let summary = session_summary(&session_id, &session, &self.models());
        self.sessions.lock().await.insert(session_id, session);
        Ok(summary)
    }
}

pub(super) fn approval_policy_for_mode(mode_id: &str, policy: &AcpSessionPolicy) -> &'static str {
    if policy.restrict_direct_tools {
        return "on-request";
    }
    match mode_id.trim() {
        "yolo" | "auto" => "never",
        "untrusted" => "untrusted",
        _ => "on-request",
    }
}

pub(super) fn codex_reattach_matches(
    session: &CodexSession,
    cwd: &Path,
    append: Option<&str>,
    policy: &AcpSessionPolicy,
) -> bool {
    session.cwd == cwd && session.system_append.as_deref() == append && session.policy == *policy
}

pub(super) fn session_summary(
    session_id: &str,
    session: &CodexSession,
    models: &[ModelInfo],
) -> AcpSessionSummary {
    let mut config_options = Vec::new();
    if !session.model_id.is_empty() {
        let mut model_opt = json!({
            "id": "model",
            "category": "model",
            "name": "Model",
            "type": "select",
            "currentValue": session.model_id,
        });
        if !models.is_empty() {
            let options: Vec<Value> = models
                .iter()
                .map(|m| json!({ "value": m.id, "name": m.name }))
                .collect();
            model_opt["options"] = json!(options);
        }
        config_options.push(model_opt);
    }
    if let Some(ref effort) = session.variant {
        let mut effort_opt = json!({
            "id": "effort",
            "category": "reasoning_effort",
            "name": "Effort",
            "type": "select",
            "currentValue": effort,
        });
        if let Some(active_model) = models.iter().find(|m| m.id == session.model_id)
            && !active_model.variants.is_empty()
        {
            let options: Vec<Value> = active_model
                .variants
                .iter()
                .map(|v| json!({ "value": v.id, "name": v.id }))
                .collect();
            effort_opt["options"] = json!(options);
        }
        config_options.push(effort_opt);
    }
    AcpSessionSummary {
        session_id: session_id.to_owned(),
        cwd: session.cwd.clone(),
        mode_id: session.mode_id.clone(),
        config_options,
        broken: false,
        system_prompt_appended: session.system_append.is_some(),
    }
}

pub(super) async fn wait_for_turn(
    session_id: &str,
    events: &mut broadcast::Receiver<AcpManagerEvent>,
    last_turn_errors: &Arc<AsyncMutex<HashMap<String, TurnOutcomeClassification>>>,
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
            Ok(Ok(AcpManagerEvent::TurnFailed {
                session_id: done,
                failure,
            })) if done == session_id => {
                return Ok(AcpPromptOutcome {
                    session_id: session_id.to_owned(),
                    stop_reason: "error".to_owned(),
                    recovered_from_broken: false,
                    failure: Some(failure),
                    rotated_to_profile: None,
                });
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                if let Some(failure) = last_turn_errors.lock().await.get(session_id).cloned() {
                    return Ok(AcpPromptOutcome {
                        session_id: session_id.to_owned(),
                        stop_reason: "error".to_owned(),
                        recovered_from_broken: false,
                        failure: Some(failure),
                        rotated_to_profile: None,
                    });
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) => return Err(AcpError::Closed),
            Err(_) => return Err(AcpError::Timeout(TURN_IDLE_TIMEOUT)),
        }
    }
}
