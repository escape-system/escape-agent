//! Session config, listing, closing, and interactive permission/question reply operations.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::super::super::error::{AcpError, Result};
use super::super::super::normalize::{resolve_elicitation_answers, resolve_user_input_answer};
use super::super::super::protocol::{RequestPermissionOutcome, SessionInfoEntry};
use super::super::super::session::DEFAULT_REQUEST_TIMEOUT;
use super::super::AntigravityAcpManager;
use super::super::handler::{PendingPermissionKind, PendingQuestionKind};
use super::super::types::{
    AcpManagerEvent, AcpSessionSummary, PendingPermissionSnapshot, PendingQuestionSnapshot,
};

impl AntigravityAcpManager {
    /// Updates client-side permission policy mode (`default`, `auto`, `auto_edit`, `yolo`).
    pub async fn set_session_mode(
        &self,
        session_id: &str,
        mode_id: &str,
    ) -> Result<AcpSessionSummary> {
        let mut sessions = self.shared.sessions.write().await;
        let Some(entry) = sessions.get_mut(session_id) else {
            return Err(AcpError::InvalidParams(format!(
                "unknown ACP session '{session_id}'"
            )));
        };
        mode_id.clone_into(&mut entry.mode_id);
        Ok(entry.summary(session_id))
    }

    /// Sets an ACP session config option (`model`, `thought_level`, ...) on the live runtime.
    pub async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let resp = client
            .set_config_option(session_id, config_id, value, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        let new_opts = resp
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut sessions = self.shared.sessions.write().await;
        let entry = sessions.get_mut(session_id).ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown ACP session '{session_id}'"))
        })?;
        if !new_opts.is_empty() {
            entry.config_options = new_opts;
        }
        Ok(entry.summary(session_id))
    }

    /// Lists sessions tracked locally plus `session/list` entries when advertised.
    pub async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<SessionInfoEntry>> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client));
        if let Some(client) = client
            && client.capabilities().can_list_sessions()
        {
            return Ok(client
                .list_sessions(cwd, None, DEFAULT_REQUEST_TIMEOUT)
                .await?
                .sessions);
        }
        let entries = self.shared.sessions.read().await;
        Ok(entries
            .iter()
            .map(|(id, e)| SessionInfoEntry {
                session_id: id.clone(),
                cwd: e.cwd.display().to_string(),
                title: None,
                updated_at: None,
                meta: None,
            })
            .collect())
    }

    /// Lists pending permission requests parked for `session_id` (useful for
    /// recovering from broadcast `RecvError::Lagged`).
    pub async fn pending_permissions(&self, session_id: &str) -> Vec<PendingPermissionSnapshot> {
        self.shared
            .pending_permissions_for_session(session_id)
            .await
    }

    /// Lists pending interactive questions scoped to `session_id` (useful for
    /// recovering from broadcast `RecvError::Lagged`).
    pub async fn pending_questions(&self, session_id: &str) -> Vec<PendingQuestionSnapshot> {
        self.shared.pending_questions_for_session(session_id).await
    }

    /// Re-emits `PermissionRequested` and `QuestionRequested` snapshots for
    /// currently parked requests (optionally filtered to `session_id`) so a
    /// subscriber recovering from `RecvError::Lagged` can catch up without
    /// losing interactive prompts.
    pub async fn reemit_pending(&self, session_id: Option<&str>) -> usize {
        self.shared.reemit_pending_snapshots(session_id).await
    }

    /// Closes an active session on the agent (when supported) and removes local state.
    pub async fn close_session(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client));
        if let Some(client) = client
            && client.capabilities().can_close()
        {
            let _ = client
                .close_session(session_id, DEFAULT_REQUEST_TIMEOUT)
                .await;
        }
        self.shared.sessions.write().await.remove(session_id);
        Ok(())
    }

    /// Resolves a pending permission prompt (`allow-once`, `allow-always`, `reject-once`, `cancelled`).
    pub async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        reply_permission_shared(&self.shared, request_id, option_id).await
    }

    /// Resolves a pending interactive question (`interaction_*` choice or `ask_question` form).
    pub async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        reply_question_shared(&self.shared, request_id, answers).await
    }
}

/// Resolves a pending permission prompt stored on `shared`.
pub(in crate::acp) async fn reply_permission_shared(
    shared: &super::super::handler::SharedRouterState,
    request_id: &str,
    option_id: Option<&str>,
) -> Result<()> {
    let entry = shared
        .pending_permissions
        .lock()
        .await
        .remove(request_id)
        .ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown pending permission '{request_id}'"))
        })?;
    shared
        .pending_permission_snapshots
        .lock()
        .await
        .remove(request_id);

    let PendingPermissionKind::Approval { params, tx } = entry;
    let outcome = match option_id {
        Some(id) if params.options.iter().any(|o| o.option_id == id) => {
            RequestPermissionOutcome::Selected {
                option_id: id.to_owned(),
            }
        }
        Some(_) => {
            let _ = tx.send(RequestPermissionOutcome::Cancelled);
            shared.emit(AcpManagerEvent::PermissionResolved {
                request_id: request_id.to_owned(),
            });
            return Err(AcpError::InvalidParams(format!(
                "permission option not offered for '{request_id}'"
            )));
        }
        None => RequestPermissionOutcome::Cancelled,
    };
    let _ = tx.send(outcome);
    shared.emit(AcpManagerEvent::PermissionResolved {
        request_id: request_id.to_owned(),
    });
    Ok(())
}

/// Resolves a pending interactive question stored on `shared`.
pub(in crate::acp) async fn reply_question_shared(
    shared: &super::super::handler::SharedRouterState,
    request_id: &str,
    answers: Option<BTreeMap<String, Vec<String>>>,
) -> Result<()> {
    let entry = shared
        .pending_questions
        .lock()
        .await
        .remove(request_id)
        .ok_or_else(|| {
            AcpError::InvalidParams(format!("unknown pending question '{request_id}'"))
        })?;
    shared
        .pending_question_snapshots
        .lock()
        .await
        .remove(request_id);

    match entry {
        PendingQuestionKind::Interaction { params, tx } => {
            let first = answers
                .as_ref()
                .and_then(|map| map.get(&params.tool_call.tool_call_id))
                .and_then(|vals| vals.first())
                .map(String::as_str);
            let outcome = first
                .and_then(|ans| resolve_user_input_answer(&params, ans))
                .unwrap_or(RequestPermissionOutcome::Cancelled);
            let _ = tx.send(outcome);
        }
        PendingQuestionKind::Elicitation { form, tx, .. } => {
            let reply = match answers {
                Some(map) => {
                    let res = resolve_elicitation_answers(&form, &map);
                    serde_json::to_value(res).unwrap_or_else(|_| json!({ "action": "cancel" }))
                }
                None => json!({ "action": "cancel" }),
            };
            let _ = tx.send(reply);
        }
    }
    shared.emit(AcpManagerEvent::QuestionResolved {
        request_id: request_id.to_owned(),
    });
    Ok(())
}
