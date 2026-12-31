//! Prompt execution, broken-session recovery, and turn cancellation for [`AntigravityAcpManager`].

use std::sync::Arc;
use std::time::Duration;

use super::super::super::error::{AcpError, Result};
use super::super::super::outcome::{
    PromptOutcomeBaseline, SessionDisposition, TurnFailureKind, TurnOutcomeClassification,
};
use super::super::super::protocol::{ContentBlock, PromptResponse};
use super::super::super::session::AcpClient;
use super::super::AntigravityAcpManager;
use super::super::attachments::prepare_prompt_blocks;
use super::super::types::{AcpManagerEvent, AcpPromptOutcome, PromptAttachment};

const MAX_STALE_PROMPT_RECOVERIES: usize = 3;
const STALE_PROMPT_BASE_SETTLE_MS: u64 = 250;
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

impl AntigravityAcpManager {
    /// Sends a turn to `session_id` (auto-recovering if the session was previously broken).
    pub async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome> {
        let _prompt_guard = if self.config.serialize_prompts {
            Some(self.prompt_lock.lock().await)
        } else {
            None
        };

        let (effective_id, recovered_from_broken) =
            self.prepare_session_for_turn(session_id).await?;
        self.shared
            .read_repair
            .lock()
            .await
            .reset_session(&effective_id);
        self.shared
            .plan_normalizer
            .lock()
            .await
            .reset_session(&effective_id);
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let turn_profile_id = self.active_profile_id();
        let blocks = prepare_prompt_blocks(client.capabilities(), text, attachments)?;
        let baseline =
            PromptOutcomeBaseline::capture_async(self.profile().gemini_home, effective_id.clone())
                .await;
        let active_count = self.shared.enter_active_turn(&effective_id);
        let active_turn_guard = ActiveTurnGuard {
            shared: &self.shared,
            session_id: effective_id.clone(),
            clear_pending_on_drop: true,
        };
        if active_count == 1 {
            self.shared.clear_pending_for_session(&effective_id).await;
        }
        let prompt_result = self
            .run_prompt_with_stale_recovery(&client, &effective_id, blocks)
            .await;
        // Drain all buffered session/update notifications (including spawn_blocking
        // diff normalization) before emitting TurnCompleted/TurnFailed or returning.
        self.flush_update_pump().await;
        // Release active-turn tracking before failure rotation so `!serialize_prompts`
        // can accurately detect whether sibling concurrent prompts are still running.
        drop(active_turn_guard);
        let resp: PromptResponse = match prompt_result {
            Ok(resp) => resp,
            Err(err) => {
                return self
                    .handle_prompt_error(
                        &effective_id,
                        &turn_profile_id,
                        recovered_from_broken,
                        err,
                    )
                    .await;
            }
        };

        let failure = baseline.classify_async(&resp.stop_reason, None).await;
        let mut rotated_to_profile = None;
        if let Some(ref fail) = failure {
            if fail.disposition == SessionDisposition::Broken
                && let Some(entry) = self.shared.sessions.write().await.get_mut(&effective_id)
            {
                entry.broken = true;
            }
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.clone(),
                failure: fail.clone(),
            });
            rotated_to_profile = self
                .handle_turn_failure_rotation(&turn_profile_id, fail.kind, fail.reset_at.as_deref())
                .await;
        } else {
            self.shared.emit(AcpManagerEvent::TurnCompleted {
                session_id: effective_id.clone(),
                stop_reason: resp.stop_reason.clone(),
            });
        }
        Ok(AcpPromptOutcome {
            session_id: effective_id,
            stop_reason: resp.stop_reason,
            recovered_from_broken,
            failure,
            rotated_to_profile,
        })
    }

    async fn prepare_session_for_turn(&self, session_id: &str) -> Result<(String, bool)> {
        let entry = self
            .shared
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown ACP session '{session_id}'"))
            })?;
        let _ = self.ensure_connected(&entry.cwd).await?;
        let still_live = self.shared.sessions.read().await.contains_key(session_id);
        if !entry.broken && still_live {
            return Ok((session_id.to_owned(), false));
        }
        if !entry.broken
            && let Some(reattached) = self
                .try_reattach_session(
                    &entry.cwd,
                    session_id,
                    &entry.mode_id,
                    entry.system_prompt_append.as_deref(),
                    &entry.policy,
                )
                .await
        {
            return Ok((reattached.session_id, false));
        }
        let fresh = self
            .new_session_with_policy(
                &entry.cwd,
                Some(&entry.mode_id),
                entry.system_prompt_append.as_deref(),
                entry.policy,
            )
            .await?;
        for opt in &entry.config_options {
            if let (Some(id), Some(val)) = (
                opt.get("id").and_then(serde_json::Value::as_str),
                opt.get("currentValue").and_then(serde_json::Value::as_str),
            ) {
                let fresh_current = fresh.config_options.iter().find_map(|o| {
                    (o.get("id").and_then(serde_json::Value::as_str) == Some(id))
                        .then(|| o.get("currentValue").and_then(serde_json::Value::as_str))
                        .flatten()
                });
                if fresh_current != Some(val) {
                    let _ = self.set_session_config(&fresh.session_id, id, val).await;
                }
            }
        }
        let _ = self.close_session(session_id).await;
        Ok((fresh.session_id, true))
    }

    async fn handle_prompt_error(
        &self,
        effective_id: &str,
        turn_profile_id: &str,
        recovered_from_broken: bool,
        err: AcpError,
    ) -> Result<AcpPromptOutcome> {
        self.shared.clear_pending_for_session(effective_id).await;
        if is_stale_running_prompt_error(&err) {
            if let Some(entry) = self.shared.sessions.write().await.get_mut(effective_id) {
                entry.broken = true;
            }
            let fail = stale_prompt_failure(&err);
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.to_owned(),
                failure: fail.clone(),
            });
            return Ok(AcpPromptOutcome {
                session_id: effective_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken,
                failure: Some(fail),
                rotated_to_profile: None,
            });
        }
        if let Some(fail) = classify_prompt_rpc_error(&err) {
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: effective_id.to_owned(),
                failure: fail.clone(),
            });
            let rotated_to_profile = self
                .handle_turn_failure_rotation(turn_profile_id, fail.kind, fail.reset_at.as_deref())
                .await;
            return Ok(AcpPromptOutcome {
                session_id: effective_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken,
                failure: Some(fail),
                rotated_to_profile,
            });
        }
        Err(err)
    }

    async fn run_prompt_with_stale_recovery(
        &self,
        client: &AcpClient,
        session_id: &str,
        blocks: Vec<ContentBlock>,
    ) -> Result<PromptResponse> {
        let idle_timeout = self.config.prompt_idle_timeout;
        let mut last_err = match client
            .prompt_with_idle_timeout(session_id, blocks.clone(), idle_timeout, || {
                self.shared.has_pending_for_session(session_id)
            })
            .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) => err,
        };
        for attempt in 0..MAX_STALE_PROMPT_RECOVERIES {
            if !is_stale_running_prompt_error(&last_err) {
                break;
            }
            tracing::warn!(
                session_id = %session_id,
                attempt = attempt + 1,
                error = %last_err,
                "ACP session rejected prompt due to stale running prompt; clearing pending prompts and sending session/cancel"
            );
            self.shared.clear_pending_for_session(session_id).await;
            let _ = client.cancel(session_id).await;
            tokio::time::sleep(Duration::from_millis(
                STALE_PROMPT_BASE_SETTLE_MS * (1_u64 << attempt),
            ))
            .await;
            match client
                .prompt_with_idle_timeout(session_id, blocks.clone(), idle_timeout, || {
                    self.shared.has_pending_for_session(session_id)
                })
                .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    /// Requests cooperative cancellation of the currently streaming prompt,
    /// releases any parked permission/question requests for `session_id`, and
    /// waits briefly for the runtime to acknowledge the stopped turn.
    pub async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await?;
        if !client
            .connection()
            .wait_for_session_idle(session_id, CANCEL_SETTLE_TIMEOUT)
            .await
        {
            tracing::debug!(
                session_id = %session_id,
                timeout_ms = CANCEL_SETTLE_TIMEOUT.as_millis(),
                "ACP session/cancel settle wait elapsed without stop acknowledgement"
            );
        }
        Ok(())
    }
}

pub(in crate::acp) struct ActiveTurnGuard<'a> {
    shared: &'a Arc<super::super::handler::SharedRouterState>,
    session_id: String,
    clear_pending_on_drop: bool,
}

impl<'a> ActiveTurnGuard<'a> {
    pub(in crate::acp) fn new(
        shared: &'a Arc<super::super::handler::SharedRouterState>,
        session_id: String,
    ) -> Self {
        Self {
            shared,
            session_id,
            clear_pending_on_drop: true,
        }
    }
}

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        let (session_remaining, total_remaining) = self.shared.leave_active_turn(&self.session_id);
        if self.clear_pending_on_drop && session_remaining == 0 {
            self.shared
                .clear_pending_for_session_on_drop(&self.session_id);
            if total_remaining == 0 {
                self.shared.clear_unowned_elicitations_on_drop();
            }
        }
    }
}

fn is_stale_running_prompt_error(err: &AcpError) -> bool {
    let AcpError::Agent { code, message, .. } = err else {
        return false;
    };
    if *code != super::super::super::protocol::codes::INTERNAL_ERROR {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("running prompt")
        && (lower.contains("waiting for a permission")
            || lower.contains("waiting for a question")
            || lower.contains("session/cancel"))
}

fn stale_prompt_failure(err: &AcpError) -> TurnOutcomeClassification {
    TurnOutcomeClassification {
        kind: TurnFailureKind::ProviderError,
        message: err.to_string(),
        code: Some("STALE_RUNNING_PROMPT".to_owned()),
        retryable: true,
        reset_at: None,
        verification_url: None,
        disposition: SessionDisposition::Broken,
        resume_with: Some("continue".to_owned()),
    }
}

pub(in crate::acp) fn classify_prompt_rpc_error(
    err: &AcpError,
) -> Option<TurnOutcomeClassification> {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let (kind, code, retryable) = if lower.contains("quota_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("usage limit")
    {
        (TurnFailureKind::QuotaExhausted, "QUOTA_EXHAUSTED", true)
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("resource_exhausted")
        || lower.contains("too many requests")
    {
        (TurnFailureKind::RateLimited, "RATE_LIMITED", true)
    } else if lower.contains("validation_required") || lower.contains("verify your") {
        (
            TurnFailureKind::ValidationRequired,
            "VALIDATION_REQUIRED",
            false,
        )
    } else {
        return None;
    };
    Some(TurnOutcomeClassification {
        kind,
        message: raw,
        code: Some(code.to_owned()),
        retryable,
        reset_at: None,
        verification_url: None,
        disposition: SessionDisposition::Reusable,
        resume_with: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::manager::AntigravityAcpConfig;
    use crate::acp::manager::handler::PendingPermissionKind;
    use crate::acp::manager::types::PendingPermissionSnapshot;
    use crate::acp::protocol::{
        PermissionOption, RequestPermissionOutcome, RequestPermissionParams, ToolCallUpdate,
    };
    use tokio::sync::oneshot;

    fn sample_params(session_id: &str) -> RequestPermissionParams {
        RequestPermissionParams {
            session_id: session_id.to_owned(),
            tool_call: ToolCallUpdate {
                tool_call_id: "tc_1".to_owned(),
                title: Some("Run".to_owned()),
                name: None,
                kind: Some("execute".to_owned()),
                status: None,
                content: None,
                locations: None,
                raw_input: None,
                raw_output: None,
                meta: None,
            },
            options: vec![PermissionOption {
                option_id: "allow".to_owned(),
                name: "Allow".to_owned(),
                kind: "allow_once".to_owned(),
                meta: None,
            }],
            meta: None,
        }
    }

    #[tokio::test]
    async fn active_turn_guard_drop_cancels_pending_permissions_for_session_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
        let mut events = manager.subscribe();

        let (tx_drop, rx_drop) = oneshot::channel();
        let (tx_keep, _rx_keep) = oneshot::channel();
        {
            let mut perms = manager.shared.pending_permissions.lock().await;
            perms.insert(
                "perm_drop".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_drop"),
                    tx: tx_drop,
                },
            );
            perms.insert(
                "perm_keep".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_keep"),
                    tx: tx_keep,
                },
            );
        }
        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_drop", "ses_drop"), ("perm_keep", "ses_keep")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }

        manager.shared.enter_active_turn("ses_prev");
        manager.shared.enter_active_turn("ses_drop");
        {
            let _guard = ActiveTurnGuard {
                shared: &manager.shared,
                session_id: "ses_drop".to_owned(),
                clear_pending_on_drop: true,
            };
        }

        assert_eq!(
            manager.shared.unique_active_turn_session(),
            crate::acp::manager::handler::ActiveTurnLookup::Unique("ses_prev".to_owned())
        );
        assert_eq!(
            rx_drop.await.expect("cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert!(
            !manager
                .shared
                .pending_permissions
                .lock()
                .await
                .contains_key("perm_drop")
        );
        assert!(
            manager
                .shared
                .pending_permissions
                .lock()
                .await
                .contains_key("perm_keep")
        );
        assert!(
            !manager
                .shared
                .pending_permission_snapshots
                .lock()
                .await
                .contains_key("perm_drop")
        );
        assert!(
            manager
                .shared
                .pending_permission_snapshots
                .lock()
                .await
                .contains_key("perm_keep")
        );
        match events.recv().await.expect("permission resolved") {
            AcpManagerEvent::PermissionResolved { request_id } => {
                assert_eq!(request_id, "perm_drop");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn overlapping_turns_track_sessions_independently_and_scope_elicitations() {
        use crate::acp::client::AcpClientHandler;
        use crate::acp::manager::handler::{
            ActiveTurnLookup, ManagerClientHandler, PendingQuestionKind, SessionEntry,
        };
        use crate::acp::manager::types::{AcpSessionPolicy, PendingQuestionSnapshot};
        use crate::acp::normalize::extract_elicitation_form;

        let dir = tempfile::tempdir().expect("tempdir");
        let ws_a = dir.path().join("ws_a");
        let ws_b = dir.path().join("ws_b");
        std::fs::create_dir_all(&ws_a).expect("ws_a");
        std::fs::create_dir_all(&ws_b).expect("ws_b");
        std::fs::write(ws_a.join("a.txt"), "alpha\n").expect("a.txt");
        std::fs::write(ws_b.join("b.txt"), "beta\n").expect("b.txt");

        let mut cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
        cfg.serialize_prompts = false;
        let manager = AntigravityAcpManager::new(cfg);
        {
            let mut sessions = manager.shared.sessions.write().await;
            sessions.insert(
                "ses_a".to_owned(),
                SessionEntry {
                    cwd: ws_a.clone(),
                    mode_id: "default".to_owned(),
                    system_prompt_append: None,
                    config_options: Vec::new(),
                    broken: false,
                    policy: AcpSessionPolicy::default(),
                    system_prompt_appended: false,
                    attached_mcp_servers: std::collections::BTreeSet::new(),
                },
            );
            sessions.insert(
                "ses_b".to_owned(),
                SessionEntry {
                    cwd: ws_b.clone(),
                    mode_id: "default".to_owned(),
                    system_prompt_append: None,
                    config_options: Vec::new(),
                    broken: false,
                    policy: AcpSessionPolicy::default(),
                    system_prompt_appended: false,
                    attached_mcp_servers: std::collections::BTreeSet::new(),
                },
            );
        }

        // Park one permission per session and one unowned (session_id: None) elicitation.
        let (tx_a, rx_a) = oneshot::channel();
        let (tx_b, mut rx_b) = oneshot::channel();
        let (tx_elicit, rx_elicit) = oneshot::channel();
        {
            let mut perms = manager.shared.pending_permissions.lock().await;
            perms.insert(
                "perm_a".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_a"),
                    tx: tx_a,
                },
            );
            perms.insert(
                "perm_b".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_b"),
                    tx: tx_b,
                },
            );
        }
        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_a", "ses_a"), ("perm_b", "ses_b")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }
        let sample_form = extract_elicitation_form(Some(&serde_json::json!({
            "type": "object",
            "properties": {
                "q1": { "type": "string", "title": "Target env?", "enum": ["dev", "prod"] }
            }
        })))
        .expect("sample elicitation form");
        {
            manager.shared.pending_questions.lock().await.insert(
                "ques_unowned".to_owned(),
                PendingQuestionKind::Elicitation {
                    session_id: None,
                    form: sample_form,
                    tx: tx_elicit,
                },
            );
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .insert(
                    "ques_unowned".to_owned(),
                    PendingQuestionSnapshot {
                        request_id: "ques_unowned".to_owned(),
                        session_id: None,
                        questions: Vec::new(),
                        message: None,
                    },
                );
        }

        let handler = ManagerClientHandler {
            shared: Arc::clone(&manager.shared),
        };
        manager.shared.enter_active_turn("ses_a");
        let guard_a = ActiveTurnGuard {
            shared: &manager.shared,
            session_id: "ses_a".to_owned(),
            clear_pending_on_drop: true,
        };
        manager.shared.enter_active_turn("ses_b");
        let guard_b = ActiveTurnGuard {
            shared: &manager.shared,
            session_id: "ses_b".to_owned(),
            clear_pending_on_drop: true,
        };

        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::Ambiguous
        );
        // Unscoped read fails closed when two turns overlap.
        assert!(
            handler
                .read_text_file(ws_a.join("a.txt").to_str().expect("utf8"), None, None)
                .await
                .is_err()
        );
        // Session-scoped read stays confined to the named session's root.
        assert_eq!(
            handler
                .read_text_file_for_session(
                    Some("ses_a"),
                    ws_a.join("a.txt").to_str().expect("utf8"),
                    None,
                    None,
                )
                .await
                .expect("read a"),
            "alpha"
        );
        assert!(
            handler
                .read_text_file_for_session(
                    Some("ses_a"),
                    ws_b.join("b.txt").to_str().expect("utf8"),
                    None,
                    None,
                )
                .await
                .is_err()
        );

        // Removing ses_a's permission leaves only the unowned elicitation; neither session may pause on it.
        assert_eq!(manager.shared.clear_pending_for_session("ses_a").await, 1);
        assert!(!manager.shared.has_pending_for_session("ses_a").await);
        assert!(manager.shared.has_pending_for_session("ses_b").await);
        assert!(
            manager
                .shared
                .pending_questions
                .lock()
                .await
                .contains_key("ques_unowned")
        );

        // Dropping turn A leaves turn B active and does not disturb ses_b or unowned elicitation.
        drop(guard_a);
        assert_eq!(
            rx_a.await.expect("perm_a cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::Unique("ses_b".to_owned())
        );
        assert!(rx_b.try_recv().is_err());
        assert!(
            manager
                .shared
                .pending_questions
                .lock()
                .await
                .contains_key("ques_unowned")
        );

        // Dropping the last active turn (B) clears ses_b and orphaned unowned elicitation.
        drop(guard_b);
        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::None
        );
        assert_eq!(
            rx_b.await.expect("perm_b cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert_eq!(
            rx_elicit.await.expect("elicit cancelled"),
            serde_json::json!({ "action": "cancel" })
        );
        assert!(manager.shared.pending_questions.lock().await.is_empty());
        assert!(
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn pending_permissions_and_reemit_pending_recover_by_session() {
        use crate::acp::manager::types::PendingQuestionSnapshot;

        let dir = tempfile::tempdir().expect("tempdir");
        let manager =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));

        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_a", "ses_a"), ("perm_b", "ses_b")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }
        {
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .insert(
                    "ques_a".to_owned(),
                    PendingQuestionSnapshot {
                        request_id: "ques_a".to_owned(),
                        session_id: Some("ses_a".to_owned()),
                        questions: Vec::new(),
                        message: None,
                    },
                );
        }

        let perms_a = manager.pending_permissions("ses_a").await;
        assert_eq!(perms_a.len(), 1);
        assert_eq!(perms_a[0].request_id, "perm_a");
        let ques_a = manager.pending_questions("ses_a").await;
        assert_eq!(ques_a.len(), 1);
        assert_eq!(ques_a[0].request_id, "ques_a");
        assert!(manager.pending_questions("ses_b").await.is_empty());

        // Fresh subscriber simulates catching up after RecvError::Lagged dropped earlier events.
        let mut rx = manager.subscribe();
        assert_eq!(manager.reemit_pending(Some("ses_a")).await, 2);
        let mut saw = Vec::new();
        for _ in 0..2 {
            match rx.recv().await.expect("reemitted event") {
                AcpManagerEvent::PermissionRequested { request } => {
                    saw.push(request.request_id);
                }
                AcpManagerEvent::QuestionRequested { request } => {
                    saw.push(request.request_id);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        saw.sort();
        assert_eq!(saw, vec!["perm_a", "ques_a"]);
        assert!(rx.try_recv().is_err());
        assert_eq!(manager.reemit_pending(None).await, 3);
    }
}
