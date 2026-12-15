//! Session, prompt execution, permission reply, and question reply operations for [`super::AntigravityAcpManager`].

mod prompt;
mod replies;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::super::error::Result;
use super::super::normalize::wire_session_mode;
use super::super::profile::{
    AntigravityProfile, filter_duplicate_mcp_servers, has_safe_acp_session_storage,
    read_profile_mcp_names, wait_for_profile_mcp_servers,
};
use super::super::protocol::InitializeResponse;
use super::super::session::{AcpClient, DEFAULT_REQUEST_TIMEOUT};
use super::handler::{SessionEntry, SharedRouterState};
use super::types::{AcpSessionPolicy, AcpSessionSummary};
use super::{AntigravityAcpManager, CONNECT_TIMEOUT};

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
                Err(super::super::error::AcpError::Unsupported(_)) if can_resume => {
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
