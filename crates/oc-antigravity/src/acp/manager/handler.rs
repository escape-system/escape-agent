//! ACP client callback router (`fs/read_text_file`, permissions, elicitations)
//! and `SessionUpdate` serializer for the SSE/event bus.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};

use super::super::client::{AcpClientHandler, read_confined_text_file};
use super::super::error::{AcpError, Result};
use super::super::normalize::{
    NormalizedElicitationForm, ReadRepair, UpdateStepsPlanNormalizer, extract_command,
    extract_elicitation_form, extract_security_warning, extract_user_input_question,
    is_user_input_request,
};
use super::super::protocol::{
    RequestPermissionOutcome, RequestPermissionParams, RequestPermissionResult, SessionUpdate,
};
use super::types::{
    AcpManagerEvent, PendingPermissionSnapshot, PendingQuestionSnapshot, PermissionChoiceSnapshot,
};

#[derive(Debug, Clone)]
pub(super) struct SessionEntry {
    pub(super) cwd: PathBuf,
    pub(super) mode_id: String,
    pub(super) system_prompt_append: Option<String>,
    pub(super) config_options: Vec<Value>,
    pub(super) broken: bool,
}

pub(super) enum PendingPermissionKind {
    Approval {
        params: RequestPermissionParams,
        tx: oneshot::Sender<RequestPermissionOutcome>,
    },
}

pub(super) enum PendingQuestionKind {
    Interaction {
        params: Box<RequestPermissionParams>,
        tx: oneshot::Sender<RequestPermissionOutcome>,
    },
    Elicitation {
        form: NormalizedElicitationForm,
        tx: oneshot::Sender<Value>,
    },
}

pub(super) struct SharedRouterState {
    pub(super) sessions: RwLock<HashMap<String, SessionEntry>>,
    pub(super) pending_permissions: Mutex<HashMap<String, PendingPermissionKind>>,
    pub(super) pending_permission_snapshots: Mutex<HashMap<String, PendingPermissionSnapshot>>,
    pub(super) pending_questions: Mutex<HashMap<String, PendingQuestionKind>>,
    pub(super) pending_question_snapshots: Mutex<HashMap<String, PendingQuestionSnapshot>>,
    pub(super) read_repair: Mutex<ReadRepair>,
    pub(super) plan_normalizer: Mutex<UpdateStepsPlanNormalizer>,
    pub(super) next_id: AtomicU64,
    pub(super) events_tx: broadcast::Sender<AcpManagerEvent>,
}

impl std::fmt::Debug for SharedRouterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRouterState")
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl SharedRouterState {
    pub(super) fn next_request_id(&self, prefix: &str) -> String {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}_{n}")
    }

    pub(super) fn emit(&self, event: AcpManagerEvent) {
        let _ = self.events_tx.send(event);
    }

    pub(super) async fn clear_all_pending(&self) {
        let perms: HashMap<String, PendingPermissionKind> = {
            let mut lock = self.pending_permissions.lock().await;
            std::mem::take(&mut *lock)
        };
        self.pending_permission_snapshots.lock().await.clear();
        for (id, entry) in perms {
            let PendingPermissionKind::Approval { tx, .. } = entry;
            let _ = tx.send(RequestPermissionOutcome::Cancelled);
            self.emit(AcpManagerEvent::PermissionResolved { request_id: id });
        }

        let questions: HashMap<String, PendingQuestionKind> = {
            let mut lock = self.pending_questions.lock().await;
            std::mem::take(&mut *lock)
        };
        self.pending_question_snapshots.lock().await.clear();
        for (id, entry) in questions {
            match entry {
                PendingQuestionKind::Interaction { tx, .. } => {
                    let _ = tx.send(RequestPermissionOutcome::Cancelled);
                }
                PendingQuestionKind::Elicitation { tx, .. } => {
                    let _ = tx.send(json!({ "action": "cancel" }));
                }
            }
            self.emit(AcpManagerEvent::QuestionResolved { request_id: id });
        }
    }
}

#[derive(Debug)]
pub(super) struct ManagerClientHandler {
    pub(super) shared: Arc<SharedRouterState>,
}

#[async_trait]
impl AcpClientHandler for ManagerClientHandler {
    async fn read_text_file(
        &self,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        let roots: Vec<PathBuf> = self
            .shared
            .sessions
            .read()
            .await
            .values()
            .map(|s| s.cwd.clone())
            .collect();
        if roots.is_empty() {
            return Err(AcpError::InvalidParams(
                "no active ACP workspace roots to confine file reads".to_owned(),
            ));
        }
        let outcome = read_confined_text_file(
            &roots,
            roots.first().map(PathBuf::as_path),
            path,
            line,
            limit,
        )
        .await;
        let served = outcome.is_ok();
        if let Some((session_id, tool_call_id)) =
            self.shared.read_repair.lock().await.attempted(path, served)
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
            return Ok(RequestPermissionResult { outcome });
        }

        let mode_id = self
            .shared
            .sessions
            .read()
            .await
            .get(&params.session_id)
            .map_or_else(|| "default".to_owned(), |s| s.mode_id.clone());

        if let Some(outcome) = evaluate_mode_auto_outcome(&mode_id, &params) {
            return Ok(RequestPermissionResult { outcome });
        }

        let req_id = self.shared.next_request_id("perm");
        let snapshot = build_permission_snapshot(&req_id, &params);
        let (tx, rx) = oneshot::channel();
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
        Ok(RequestPermissionResult { outcome })
    }

    async fn elicit(&self, params: Value) -> Result<Value> {
        let Some(form) = extract_elicitation_form(params.get("requestedSchema")) else {
            return Ok(json!({ "action": "cancel" }));
        };
        let req_id = self.shared.next_request_id("ques");
        let snapshot = PendingQuestionSnapshot {
            request_id: req_id.clone(),
            session_id: None,
            questions: form.questions.clone(),
            message: params
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let (tx, rx) = oneshot::channel();
        self.shared.pending_questions.lock().await.insert(
            req_id.clone(),
            PendingQuestionKind::Elicitation { form, tx },
        );
        self.shared
            .pending_question_snapshots
            .lock()
            .await
            .insert(req_id, snapshot.clone());
        self.shared
            .emit(AcpManagerEvent::QuestionRequested { request: snapshot });
        Ok(rx.await.unwrap_or_else(|_| json!({ "action": "cancel" })))
    }
}

fn evaluate_mode_auto_outcome(
    mode_id: &str,
    params: &RequestPermissionParams,
) -> Option<RequestPermissionOutcome> {
    let allow = params.allow_option()?;
    let matches_auto = match mode_id {
        "yolo" => true,
        "auto_edit" => params.tool_call.kind.as_deref() == Some("edit"),
        "auto" => is_our_mcp_request(params),
        _ => false,
    };
    matches_auto.then(|| RequestPermissionOutcome::Selected {
        option_id: allow.option_id.clone(),
    })
}

fn is_our_mcp_request(params: &RequestPermissionParams) -> bool {
    let raw = params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(Value::as_object);
    raw.and_then(|o| o.get("ServerName").and_then(Value::as_str))
        .is_some_and(|name| matches!(name, "escape-agent" | "opencode"))
}

fn build_permission_snapshot(
    req_id: &str,
    params: &RequestPermissionParams,
) -> PendingPermissionSnapshot {
    let command = extract_command(
        params.tool_call.raw_input.as_ref(),
        params.tool_call.raw_output.as_ref(),
    );
    let options = params
        .options
        .iter()
        .map(|opt| PermissionChoiceSnapshot {
            option_id: opt.option_id.clone(),
            name: opt.name.clone(),
            kind: opt.kind.clone(),
            security_warning: extract_security_warning(opt.meta.as_ref()),
        })
        .collect();
    PendingPermissionSnapshot {
        request_id: req_id.to_owned(),
        session_id: params.session_id.clone(),
        tool_call_id: params.tool_call.tool_call_id.clone(),
        title: params.tool_call.title.clone(),
        kind: params.tool_call.kind.clone(),
        command,
        options,
    }
}

pub(super) fn serialize_session_update(update: &SessionUpdate) -> Option<Value> {
    let mut val = match update {
        SessionUpdate::UserMessageChunk(c) => json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::AgentMessageChunk(c) => json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::AgentThoughtChunk(c) => json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": c.message_id,
            "content": c.content,
        }),
        SessionUpdate::ToolCall(t) => with_update_kind(serde_json::to_value(t).ok()?, "tool_call"),
        SessionUpdate::ToolCallUpdate(t) => {
            with_update_kind(serde_json::to_value(t).ok()?, "tool_call_update")
        }
        SessionUpdate::Usage(u) => with_update_kind(serde_json::to_value(u).ok()?, "usage_update"),
        SessionUpdate::Plan(v)
        | SessionUpdate::Notice(v)
        | SessionUpdate::AvailableCommands(v)
        | SessionUpdate::Mode(v)
        | SessionUpdate::ConfigOption(v)
        | SessionUpdate::Info(v)
        | SessionUpdate::Other(v) => v.clone(),
    };
    if let Some(obj) = val.as_object_mut()
        && obj.get("messageId").is_some_and(Value::is_null)
    {
        obj.remove("messageId");
    }
    Some(val)
}

fn with_update_kind(mut val: Value, kind: &str) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("sessionUpdate".to_owned(), Value::String(kind.to_owned()));
    }
    val
}
