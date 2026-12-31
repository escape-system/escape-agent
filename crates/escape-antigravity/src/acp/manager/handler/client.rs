//! Manager-side `AcpClientHandler` callbacks for fs reads, permissions, and elicitations.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::super::super::client::{AcpClientHandler, read_confined_text_file};
use super::super::super::error::{AcpError, Result};
use super::super::super::normalize::{
    extract_elicitation_form, extract_user_input_question, is_user_input_request,
};
use super::super::super::protocol::{
    RequestPermissionOutcome, RequestPermissionParams, RequestPermissionResult,
};
use super::super::types::{AcpManagerEvent, AcpSessionPolicy, PendingQuestionSnapshot};
use super::permissions::{
    build_permission_snapshot, evaluate_mode_auto_outcome, policy_blocks_tool_call,
};
use super::state::{
    ActiveTurnLookup, PendingPermissionKind, PendingQuestionKind, SharedRouterState,
};

#[derive(Debug)]
pub(in crate::acp) struct ManagerClientHandler {
    pub(in crate::acp) shared: Arc<SharedRouterState>,
}

#[async_trait]
impl AcpClientHandler for ManagerClientHandler {
    async fn read_text_file(
        &self,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        self.read_text_file_for_session(None, path, line, limit)
            .await
    }

    async fn read_text_file_for_session(
        &self,
        session_id: Option<&str>,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        let active_session_id = if let Some(sid) =
            session_id.map(str::trim).filter(|s| !s.is_empty())
        {
            if !self.shared.is_turn_active(sid) {
                return Err(AcpError::InvalidParams(format!(
                    "ACP session '{sid}' has no active turn to confine file reads"
                )));
            }
            sid.to_owned()
        } else {
            match self.shared.unique_active_turn_session() {
                ActiveTurnLookup::Unique(sid) => sid,
                ActiveTurnLookup::None => {
                    return Err(AcpError::InvalidParams(
                        "no active ACP turn session to confine file reads".to_owned(),
                    ));
                }
                ActiveTurnLookup::Ambiguous => {
                    return Err(AcpError::InvalidParams(
                        "multiple active ACP turn sessions; cannot confine fs/read_text_file without sessionId or serialize_prompts"
                            .to_owned(),
                    ));
                }
            }
        };
        let entry = self
            .shared
            .sessions
            .read()
            .await
            .get(&active_session_id)
            .cloned()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!(
                    "unknown active ACP session '{active_session_id}' for file read"
                ))
            })?;
        if entry.policy.restrict_direct_tools {
            return Err(AcpError::InvalidParams(
                "Blocked by Complex Mode root delegation policy: direct filesystem reads are disabled on this root session. Call the `escape-agent` MCP `subagent` tool (e.g. `agent=\"organizer\"`) instead."
                    .to_owned(),
            ));
        }
        let roots = vec![entry.cwd.clone()];
        let outcome = read_confined_text_file(&roots, Some(&entry.cwd), path, line, limit).await;
        let served = outcome.is_ok();
        if let Some((session_id, tool_call_id)) = self
            .shared
            .read_repair
            .lock()
            .await
            .attempted_for_session(&active_session_id, path, served)
        {
            self.shared.emit(AcpManagerEvent::SessionUpdate {
                session_id,
                update: json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tool_call_id,
                    "status": "completed",
                }),
            });
        }
        outcome
    }

    async fn write_text_file(&self, _path: &str, _content: &str) -> Result<()> {
        Err(AcpError::Unsupported("fs/write_text_file"))
    }

    async fn request_permission(
        &self,
        params: RequestPermissionParams,
    ) -> Result<RequestPermissionResult> {
        if is_user_input_request(&params)
            && let Some(question) = extract_user_input_question(&params)
        {
            let req_id = self.shared.next_request_id("ques");
            let snapshot = PendingQuestionSnapshot {
                request_id: req_id.clone(),
                session_id: Some(params.session_id.clone()),
                questions: vec![question],
                message: params.tool_call.title.clone(),
            };
            let (tx, rx) = oneshot::channel();
            let mut guard = PendingEntryGuard {
                shared: &self.shared,
                request_id: req_id.clone(),
                kind: PendingEntryKind::Question,
                armed: true,
            };
            self.shared.pending_questions.lock().await.insert(
                req_id.clone(),
                PendingQuestionKind::Interaction {
                    params: Box::new(params),
                    tx,
                },
            );
            self.shared
                .pending_question_snapshots
                .lock()
                .await
                .insert(req_id, snapshot.clone());
            self.shared
                .emit(AcpManagerEvent::QuestionRequested { request: snapshot });
            let outcome = rx.await.unwrap_or(RequestPermissionOutcome::Cancelled);
            guard.armed = false;
            return Ok(RequestPermissionResult { outcome });
        }

        let (mode_id, policy, attached_mcp_servers) = self
            .shared
            .sessions
            .read()
            .await
            .get(&params.session_id)
            .map_or_else(
                || {
                    (
                        "default".to_owned(),
                        AcpSessionPolicy::default(),
                        BTreeSet::new(),
                    )
                },
                |s| {
                    (
                        s.mode_id.clone(),
                        s.policy.clone(),
                        s.attached_mcp_servers.clone(),
                    )
                },
            );

        if policy_blocks_tool_call(&policy, &params, &attached_mcp_servers) {
            return Ok(RequestPermissionResult {
                outcome: params.reject_outcome(),
            });
        }

        if let Some(outcome) = evaluate_mode_auto_outcome(&mode_id, &params, &attached_mcp_servers)
        {
            return Ok(RequestPermissionResult { outcome });
        }

        let req_id = self.shared.next_request_id("perm");
        let snapshot = build_permission_snapshot(&req_id, &params);
        let (tx, rx) = oneshot::channel();
        let mut guard = PendingEntryGuard {
            shared: &self.shared,
            request_id: req_id.clone(),
            kind: PendingEntryKind::Permission,
            armed: true,
        };
        self.shared.pending_permissions.lock().await.insert(
            req_id.clone(),
            PendingPermissionKind::Approval { params, tx },
        );
        self.shared
            .pending_permission_snapshots
            .lock()
            .await
            .insert(req_id, snapshot.clone());
        self.shared
            .emit(AcpManagerEvent::PermissionRequested { request: snapshot });
        let outcome = rx.await.unwrap_or(RequestPermissionOutcome::Cancelled);
        guard.armed = false;
        Ok(RequestPermissionResult { outcome })
    }

    async fn elicit(&self, params: Value) -> Result<Value> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.elicit_for_session(session_id.as_deref(), params).await
    }

    async fn elicit_for_session(&self, session_id: Option<&str>, params: Value) -> Result<Value> {
        let Some(form) = extract_elicitation_form(params.get("requestedSchema")) else {
            return Ok(json!({ "action": "cancel" }));
        };
        let session_id = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| match self.shared.unique_active_turn_session() {
                ActiveTurnLookup::Unique(sid) => Some(sid),
                ActiveTurnLookup::None | ActiveTurnLookup::Ambiguous => None,
            });
        let req_id = self.shared.next_request_id("ques");
        let snapshot = PendingQuestionSnapshot {
            request_id: req_id.clone(),
            session_id: session_id.clone(),
            questions: form.questions.clone(),
            message: params
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let (tx, rx) = oneshot::channel();
        let mut guard = PendingEntryGuard {
            shared: &self.shared,
            request_id: req_id.clone(),
            kind: PendingEntryKind::Question,
            armed: true,
        };
        self.shared.pending_questions.lock().await.insert(
            req_id.clone(),
            PendingQuestionKind::Elicitation {
                session_id,
                form,
                tx,
            },
        );
        self.shared
            .pending_question_snapshots
            .lock()
            .await
            .insert(req_id, snapshot.clone());
        self.shared
            .emit(AcpManagerEvent::QuestionRequested { request: snapshot });
        let reply = rx.await.unwrap_or_else(|_| json!({ "action": "cancel" }));
        guard.armed = false;
        Ok(reply)
    }
}

enum PendingEntryKind {
    Permission,
    Question,
}

struct PendingEntryGuard<'a> {
    shared: &'a Arc<SharedRouterState>,
    request_id: String,
    kind: PendingEntryKind,
    armed: bool,
}

impl Drop for PendingEntryGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match self.kind {
            PendingEntryKind::Permission => {
                self.shared
                    .remove_pending_permission_on_drop(&self.request_id);
            }
            PendingEntryKind::Question => {
                self.shared
                    .remove_pending_question_on_drop(&self.request_id);
            }
        }
    }
}
