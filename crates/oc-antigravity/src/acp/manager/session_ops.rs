//! Session, prompt execution, permission reply, and question reply operations for [`super::AntigravityAcpManager`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::super::error::{AcpError, Result};
use super::super::normalize::{
    resolve_elicitation_answers, resolve_user_input_answer, wire_session_mode,
};
use super::super::outcome::{
    PromptOutcomeBaseline, SessionDisposition, TurnFailureKind, TurnOutcomeClassification,
};
use super::super::profile::{
    AntigravityProfile, filter_duplicate_mcp_servers, has_safe_acp_session_storage,
    read_profile_mcp_names, wait_for_profile_mcp_servers,
};
use super::super::protocol::{
    InitializeResponse, PromptResponse, RequestPermissionOutcome, SessionInfoEntry,
};
use super::super::session::{AcpClient, DEFAULT_REQUEST_TIMEOUT};
use super::attachments::prepare_prompt_blocks;
use super::handler::{PendingPermissionKind, PendingQuestionKind, SessionEntry, SharedRouterState};
use super::types::{
    AcpManagerEvent, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary, PromptAttachment,
};
use super::{AntigravityAcpManager, CONNECT_TIMEOUT};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);
const MCP_SETTLE_TIMEOUT: Duration = Duration::from_secs(3);

impl AntigravityAcpManager {
    /// Opens a new isolated ACP session in `cwd`, attaching `escape-agent mcp` if configured.
    pub async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_prompt_append: Option<&str>,
    ) -> Result<AcpSessionSummary> {
        self.new_session_with_policy(
            cwd,
            mode_id,
            system_prompt_append,
            AcpSessionPolicy::default(),
        )
        .await
    }

    /// Opens a new isolated ACP session with explicit runtime policy & MCP bridge binding.
    pub async fn new_session_with_policy(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_prompt_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        let abs_cwd = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        let client = self.ensure_connected(&abs_cwd).await?;
        let init = client.initialize_response().clone();
        let mcp_servers = self.build_session_mcp_servers(&abs_cwd, &policy).await;
        let normalized_append = system_prompt_append
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let meta = AntigravityProfile::session_meta(
            normalized_append.as_deref(),
            client.capabilities().can_append_system_prompt(),
        );
        let system_prompt_appended = meta.is_some();
        let resp = client
            .new_session_with_meta(&abs_cwd, mcp_servers, meta, CONNECT_TIMEOUT)
            .await?;
        let requested_mode = mode_id.unwrap_or("default");
        Self::apply_wire_mode(&client, &resp.session_id, requested_mode, &init).await;

        let config_options = extract_config_options(resp.config_options.as_ref());
        let entry = SessionEntry {
            cwd: abs_cwd,
            mode_id: requested_mode.to_owned(),
            system_prompt_append: normalized_append,
            config_options,
            broken: false,
            policy,
            system_prompt_appended,
        };
        let summary = entry.summary(&resp.session_id);
        self.shared
            .sessions
            .write()
            .await
            .insert(resp.session_id, entry);
        Ok(summary)
    }

    pub(super) async fn try_reattach_session(
        &self,
        abs_cwd: &Path,
        session_id: &str,
        requested_mode: &str,
        normalized_append: Option<&str>,
        policy: &AcpSessionPolicy,
    ) -> Option<AcpSessionSummary> {
        if policy.policy_key.as_deref() == Some("agent=compaction") {
            return None;
        }
        if !has_safe_acp_session_storage(&self.profile().gemini_home, session_id) {
            tracing::warn!(
                session_id = %session_id,
                "refusing ACP session/load due to unsafe or invalid session storage path"
            );
            return None;
        }
        let client = self.ensure_connected(abs_cwd).await.ok()?;
        let can_load = client.capabilities().can_load_session();
        let can_resume = client.capabilities().can_resume();
        if !can_load && !can_resume {
            return None;
        }

        let mcp_servers = self.build_session_mcp_servers(abs_cwd, policy).await;
        let meta = AntigravityProfile::session_meta(
            normalized_append,
            client.capabilities().can_append_system_prompt(),
        );
        let system_prompt_appended = meta.is_some();

        let suppress_guard = SuppressSessionGuard::new(&self.shared, session_id);
        let load_res = if can_load {
            let res = client
                .load_session_with_meta(
                    session_id,
                    abs_cwd,
                    mcp_servers.clone(),
                    meta.clone(),
                    CONNECT_TIMEOUT,
                )
                .await;
            match res {
                Err(AcpError::Unsupported(_)) if can_resume => {
                    client
                        .resume_session_with_meta(
                            session_id,
                            abs_cwd,
                            mcp_servers,
                            meta,
                            CONNECT_TIMEOUT,
                        )
                        .await
                }
                other => other,
            }
        } else {
            client
                .resume_session_with_meta(session_id, abs_cwd, mcp_servers, meta, CONNECT_TIMEOUT)
                .await
        };
        // Wait for the update pump to drop all queued replay events while suppressed before unmasking.
        self.flush_update_pump().await;
        drop(suppress_guard);

        let resp = match load_res {
            Ok(resp) => resp,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    session_id = %session_id,
                    "ACP session/load failed; falling back to fresh session"
                );
                return None;
            }
        };

        Self::apply_wire_mode(
            &client,
            session_id,
            requested_mode,
            client.initialize_response(),
        )
        .await;
        let config_options = extract_config_options(resp.get("configOptions"));
        let entry = SessionEntry {
            cwd: abs_cwd.to_path_buf(),
            mode_id: requested_mode.to_owned(),
            system_prompt_append: normalized_append.map(str::to_owned),
            config_options,
            broken: false,
            policy: policy.clone(),
            system_prompt_appended,
        };
        let summary = entry.summary(session_id);
        self.shared
            .sessions
            .write()
            .await
            .insert(session_id.to_owned(), entry);
        Some(summary)
    }

    async fn apply_wire_mode(
        client: &AcpClient,
        session_id: &str,
        requested_mode: &str,
        _init: &InitializeResponse,
    ) {
        let mode = wire_session_mode(requested_mode);
        let _ = client
            .set_mode(session_id, mode, DEFAULT_REQUEST_TIMEOUT)
            .await;
    }

    async fn build_session_mcp_servers(&self, cwd: &Path, policy: &AcpSessionPolicy) -> Vec<Value> {
        let Some(exe) = &self.config.mcp_bridge_exe else {
            return Vec::new();
        };
        let profile = self.profile();
        let log_file = profile.acp_dir.join("acp.log");
        wait_for_profile_mcp_servers(&profile.gemini_home, &log_file, MCP_SETTLE_TIMEOUT).await;
        let profile_names: BTreeSet<String> = read_profile_mcp_names(&profile.gemini_home);

        let mut args = vec!["mcp".to_owned(), "-C".to_owned(), cwd.display().to_string()];
        if policy.restrict_direct_tools {
            args.push("--no-direct-tools".to_owned());
        } else if policy.read_only_direct_tools {
            args.push("--read-only".to_owned());
        }
        if let Some(opencode_sid) = &policy.opencode_session_id {
            args.push("--session".to_owned());
            args.push(opencode_sid.clone());
        }
        let mut env: Vec<Value> = Vec::new();
        if let Some(bridge) = self.mcp_bridge() {
            if let Some(path) = bridge.bridge_file {
                args.push("--bridge-file".to_owned());
                args.push(path.display().to_string());
            } else if let Some(url) = bridge.server_url {
                args.push("--server-url".to_owned());
                args.push(url);
                if let Some(token) = bridge.bearer_token {
                    env.push(json!({
                        "name": "OPENCODE_MCP_BRIDGE_TOKEN",
                        "value": token,
                    }));
                }
            }
        }
        let server_name = if policy.restrict_direct_tools {
            "escape-agent-orchestrator"
        } else {
            "escape-agent"
        };
        let raw_servers = vec![json!({
            "name": server_name,
            "command": exe.display().to_string(),
            "args": args,
            "env": env,
        })];
        filter_duplicate_mcp_servers(raw_servers, &profile_names)
    }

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

    /// Closes an active session on the agent (when supported) and removes local state.
    pub async fn close_session(&self, session_id: &str) -> Result<()> {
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
        let entry = self
            .shared
            .pending_permissions
            .lock()
            .await
            .remove(request_id)
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown pending permission '{request_id}'"))
            })?;
        self.shared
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
                self.shared.emit(AcpManagerEvent::PermissionResolved {
                    request_id: request_id.to_owned(),
                });
                return Err(AcpError::InvalidParams(format!(
                    "permission option not offered for '{request_id}'"
                )));
            }
            None => RequestPermissionOutcome::Cancelled,
        };
        let _ = tx.send(outcome);
        self.shared.emit(AcpManagerEvent::PermissionResolved {
            request_id: request_id.to_owned(),
        });
        Ok(())
    }

    /// Resolves a pending interactive question (`interaction_*` choice or `ask_question` form).
    pub async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        let entry = self
            .shared
            .pending_questions
            .lock()
            .await
            .remove(request_id)
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown pending question '{request_id}'"))
            })?;
        self.shared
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
            PendingQuestionKind::Elicitation { form, tx } => {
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
        self.shared.emit(AcpManagerEvent::QuestionResolved {
            request_id: request_id.to_owned(),
        });
        Ok(())
    }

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

        self.shared.read_repair.lock().await.reset();
        let (effective_id, recovered_from_broken) =
            self.prepare_session_for_turn(session_id).await?;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        let blocks = prepare_prompt_blocks(client.capabilities(), text, attachments)?;
        let baseline = PromptOutcomeBaseline::capture(&self.profile().gemini_home, &effective_id);
        *self
            .shared
            .active_turn_session_id
            .write()
            .expect("active acp session lock") = Some(effective_id.clone());
        let _active_turn_guard = ActiveTurnGuard(&self.shared.active_turn_session_id);
        let resp: PromptResponse = match client.prompt(&effective_id, blocks, PROMPT_TIMEOUT).await
        {
            Ok(resp) => resp,
            Err(err) => {
                if let Some(fail) = classify_prompt_rpc_error(&err) {
                    self.shared.emit(AcpManagerEvent::TurnFailed {
                        session_id: effective_id.clone(),
                        failure: fail.clone(),
                    });
                    let rotated_to_profile = self
                        .handle_turn_failure_rotation(fail.kind, fail.reset_at.as_deref())
                        .await;
                    return Ok(AcpPromptOutcome {
                        session_id: effective_id,
                        stop_reason: "error".to_owned(),
                        recovered_from_broken,
                        failure: Some(fail),
                        rotated_to_profile,
                    });
                }
                return Err(err);
            }
        };

        let failure = baseline.classify(&resp.stop_reason, None);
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
                .handle_turn_failure_rotation(fail.kind, fail.reset_at.as_deref())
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
        let _ = self.close_session(session_id).await;
        Ok((fresh.session_id, true))
    }

    /// Requests cooperative cancellation of the currently streaming prompt.
    pub async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await
    }
}

struct ActiveTurnGuard<'a>(&'a std::sync::RwLock<Option<String>>);

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        *self.0.write().expect("active acp session lock") = None;
    }
}

struct SuppressSessionGuard {
    shared: Arc<SharedRouterState>,
    session_id: String,
}

impl SuppressSessionGuard {
    fn new(shared: &Arc<SharedRouterState>, session_id: &str) -> Self {
        shared.suppress_session(session_id);
        Self {
            shared: Arc::clone(shared),
            session_id: session_id.to_owned(),
        }
    }
}

impl Drop for SuppressSessionGuard {
    fn drop(&mut self) {
        self.shared.unsuppress_session(&self.session_id);
    }
}

fn extract_config_options(config_options: Option<&Value>) -> Vec<Value> {
    config_options
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn classify_prompt_rpc_error(err: &AcpError) -> Option<TurnOutcomeClassification> {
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
