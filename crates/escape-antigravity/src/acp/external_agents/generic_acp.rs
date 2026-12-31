//! Real ACP v1 driver for any official external coding agent binary
//! (`claude-agent-acp`, `gemini --experimental-acp`, `copilot --acp`,
//! `kiro-cli acp`, `goose acp`, or ACP Registry entries).
//!
//! Reuses the hardened ACP transport (`RuntimeProcess`, `AcpClient`,
//! `ManagerClientHandler`, `SharedRouterState`, `SessionUpdatePump`, and the
//! shared `escape-agent mcp` bridge builder). Never reads or scrapes vendor
//! OAuth tokens from user home directories.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use escape_llm::{Activation, Catalog, ModelInfo, ProviderInfo, ResolvedModel};
use escape_types::{
    ExternalAgentAvailability, ExternalAgentDescriptor, ExternalAgentKind, ExternalAgentProtocol,
    ExternalAgentStatus,
};
use serde_json::Value;
use tokio::sync::{Mutex, broadcast};

use super::super::catalog::{
    normalize_provider_model_id, parse_acp_config_models_for, provider_fallback_resolved_model,
    resolve_provider_catalog_model, select_provider_model_configs,
};
use super::super::discovery::{
    AntigravityRuntime, RuntimeSource, RuntimeVersion, probe_version_string_with_env, which,
};
use super::super::error::{AcpError, Result};
use super::super::manager::handler::{ManagerClientHandler, SessionEntry, SharedRouterState};
use super::super::manager::pump::SessionUpdatePump;
use super::super::manager::session_ops::{
    ActiveTurnGuard, build_bridge_mcp_server, classify_prompt_rpc_error, extract_config_options,
    extract_mcp_server_names, reply_permission_shared, reply_question_shared,
};
use super::super::manager::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary,
    CONNECT_TIMEOUT, EVENT_BUS_CAPACITY, PromptAttachment, prepare_prompt_blocks,
};
use super::super::normalize::wire_session_mode;
use super::super::outcome::{SessionDisposition, TurnFailureKind, TurnOutcomeClassification};
use super::super::process::RuntimeProcess;
use super::super::profile::{filter_duplicate_mcp_servers, is_sign_in_required_rpc};
use super::super::session::{AcpClient, AcpClientOptions, DEFAULT_REQUEST_TIMEOUT};
use super::driver::{ExternalAgentDriver, PrepareExternalSessionRequest};

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PROMPT_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Nested-session environment leak variables stripped per vendor family so
/// spawning a CLI inside an existing vendor session never confuses auth or IPC.
fn vendor_removed_env_keys(kind: ExternalAgentKind) -> &'static [&'static str] {
    match kind {
        ExternalAgentKind::ClaudeCode => &[
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_ENTRYPOINT",
        ],
        ExternalAgentKind::Antigravity
        | ExternalAgentKind::Codex
        | ExternalAgentKind::GeminiCli
        | ExternalAgentKind::Copilot
        | ExternalAgentKind::Kiro
        | ExternalAgentKind::Goose
        | ExternalAgentKind::Registry
        | ExternalAgentKind::Custom => &[],
    }
}

/// Configuration knobs for constructing a [`GenericAcpDriver`].
#[derive(Debug, Clone)]
pub struct GenericAcpConfig {
    /// Explicit executable path override (takes precedence over `PATH` discovery).
    pub configured_binary: Option<PathBuf>,
    /// Path to `escape-agent` binary for `escape-agent mcp` stdio bridging.
    pub mcp_bridge_exe: Option<PathBuf>,
    /// Serialize `session/prompt` calls across sessions on this driver.
    pub serialize_prompts: bool,
    /// Additional environment variables supplied on child spawn.
    pub extra_env: Vec<(String, String)>,
    /// Serve `fs/read_text_file` through the confined client reader.
    pub client_file_reads: bool,
    /// Idle timeout for `session/prompt` turns (paused while awaiting user replies).
    pub prompt_idle_timeout: Duration,
    /// Timeout for `--version` discovery probes.
    pub probe_timeout: Duration,
    /// Timeout for `initialize` and `session/new` RPC handshakes.
    pub connect_timeout: Duration,
}

impl Default for GenericAcpConfig {
    fn default() -> Self {
        Self {
            configured_binary: None,
            mcp_bridge_exe: None,
            serialize_prompts: true,
            extra_env: Vec::new(),
            client_file_reads: true,
            prompt_idle_timeout: DEFAULT_PROMPT_IDLE_TIMEOUT,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
        }
    }
}

struct GenericLiveRuntime {
    client: Arc<AcpClient>,
    _runtime: AntigravityRuntime,
}

#[derive(Debug, Clone)]
struct ResolvedBinary {
    program: PathBuf,
    source: RuntimeSource,
    version_string: Option<String>,
    parsed_version: Option<RuntimeVersion>,
}

/// Generic [`ExternalAgentDriver`] speaking ACP v1 over stdio to any official
/// vendor CLI or ACP Registry adapter binary.
pub struct GenericAcpDriver {
    descriptor: ExternalAgentDescriptor,
    config: GenericAcpConfig,
    live: Mutex<Option<GenericLiveRuntime>>,
    prompt_lock: Mutex<()>,
    shared: Arc<SharedRouterState>,
    pump: SessionUpdatePump,
    mcp_bridge: std::sync::RwLock<Option<AcpMcpBridgeTarget>>,
    discovered_models: std::sync::RwLock<Vec<ModelInfo>>,
    verified_ready: AtomicBool,
    cached_binary: std::sync::RwLock<Option<ResolvedBinary>>,
}

impl std::fmt::Debug for GenericAcpDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenericAcpDriver")
            .field("id", &self.descriptor.id)
            .field("provider_id", &self.descriptor.provider_id)
            .field("protocol", &self.descriptor.protocol)
            .field(
                "verified_ready",
                &self.verified_ready.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl GenericAcpDriver {
    /// Creates a new ACP v1 driver for `descriptor` without spawning or probing eagerly.
    #[must_use]
    pub fn new(descriptor: ExternalAgentDescriptor, config: GenericAcpConfig) -> Self {
        Self {
            descriptor,
            config,
            live: Mutex::new(None),
            prompt_lock: Mutex::new(()),
            shared: SharedRouterState::new(EVENT_BUS_CAPACITY),
            pump: SessionUpdatePump::new(),
            mcp_bridge: std::sync::RwLock::new(None),
            discovered_models: std::sync::RwLock::new(Vec::new()),
            verified_ready: AtomicBool::new(false),
            cached_binary: std::sync::RwLock::new(None),
        }
    }

    fn canonical_vendor_slug(&self) -> Option<String> {
        let slug = self
            .descriptor
            .vendor
            .split('/')
            .next()
            .unwrap_or(&self.descriptor.vendor)
            .trim()
            .to_ascii_lowercase()
            .replace(' ', "-");
        (!slug.is_empty()).then_some(slug)
    }

    fn record_discovered_config_options(&self, config_options: &[Value]) {
        let vendor = self.canonical_vendor_slug();
        let parsed = parse_acp_config_models_for(
            &self.descriptor.provider_id,
            vendor.as_deref(),
            config_options,
        );
        if parsed.is_empty() {
            return;
        }
        *self
            .discovered_models
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = parsed;
    }

    fn current_mcp_bridge(&self) -> Option<AcpMcpBridgeTarget> {
        self.mcp_bridge
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn build_session_mcp_servers(&self, cwd: &Path, policy: &AcpSessionPolicy) -> Vec<Value> {
        let Some(exe) = &self.config.mcp_bridge_exe else {
            return Vec::new();
        };
        let (_name, server_entry) =
            build_bridge_mcp_server(exe, cwd, policy, self.current_mcp_bridge());
        filter_duplicate_mcp_servers(vec![server_entry], &BTreeSet::new())
    }

    async fn resolve_binary(&self) -> Option<ResolvedBinary> {
        let configured = self.config.configured_binary.clone();
        let names = self.descriptor.binary_names.clone();
        let found = tokio::task::spawn_blocking(move || {
            if let Some(path) = configured
                && path.is_file()
            {
                return Some((path, RuntimeSource::Configured));
            }
            names
                .into_iter()
                .find_map(|name| which(&name).map(|path| (path, RuntimeSource::Path)))
        })
        .await
        .ok()
        .flatten()?;

        let (program, source) = found;
        let extra_strip = vendor_removed_env_keys(self.descriptor.kind);
        let version_string = probe_version_string_with_env(
            &program,
            self.config.probe_timeout,
            extra_strip,
            &self.config.extra_env,
        )
        .await;
        let parsed_version = version_string.as_deref().and_then(RuntimeVersion::parse);
        let resolved = ResolvedBinary {
            program,
            source,
            version_string,
            parsed_version,
        };
        *self
            .cached_binary
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(resolved.clone());
        Some(resolved)
    }

    fn spawn_args(&self) -> Vec<String> {
        self.descriptor.default_args.clone()
    }

    async fn ensure_connected(&self, cwd: &Path) -> Result<Arc<AcpClient>> {
        if self.descriptor.protocol != ExternalAgentProtocol::AcpV1 {
            return Err(AcpError::Unsupported(
                "external agent uses a non-ACP protocol requiring a dedicated adapter driver",
            ));
        }
        let mut live_guard = self.live.lock().await;
        if let Some(existing) = live_guard.as_ref()
            && !existing.client.is_closed()
        {
            return Ok(Arc::clone(&existing.client));
        }

        let resolved = self.resolve_binary().await.ok_or_else(|| {
            AcpError::RuntimeNotFound(
                self.descriptor
                    .install_hint
                    .clone()
                    .unwrap_or_else(|| format!("binary not found for `{}`", self.descriptor.id)),
            )
        })?;

        if let Some(min) = self
            .descriptor
            .min_version
            .as_deref()
            .and_then(RuntimeVersion::parse)
            && let Some(found) = resolved.parsed_version
            && found < min
        {
            return Err(AcpError::RuntimeTooOld {
                found,
                minimum: min,
            });
        }

        let runtime = AntigravityRuntime {
            program: resolved.program,
            source: resolved.source,
            version: resolved
                .parsed_version
                .unwrap_or_else(|| RuntimeVersion::new(0, 0, 0)),
        };

        let had_existing = live_guard.is_some();
        if let Some(existing) = live_guard.take() {
            match Arc::try_unwrap(existing.client) {
                Ok(client) => client.shutdown().await,
                Err(shared) => shared.close().await,
            }
        }

        let args = self.spawn_args();
        let extra_strip = vendor_removed_env_keys(self.descriptor.kind);
        let process = RuntimeProcess::spawn_with_args_and_strip(
            &runtime,
            cwd,
            &args,
            &self.config.extra_env,
            extra_strip,
        )?;
        let handler = Arc::new(ManagerClientHandler {
            shared: Arc::clone(&self.shared),
        });
        let options = AcpClientOptions {
            read_text_file: self.config.client_file_reads,
            write_text_file: false,
            terminal: false,
            auth_terminal: false,
            auth_url_tx: None,
        };
        let client = Arc::new(
            AcpClient::connect_with_options(process, handler, self.config.connect_timeout, options)
                .await
                .inspect_err(|err| {
                    if let AcpError::Agent { code, message, .. } = err
                        && is_sign_in_required_rpc(*code, message)
                    {
                        self.verified_ready.store(false, Ordering::Release);
                    }
                })?,
        );

        self.shared.clear_all_pending().await;
        let stale_session_ids: Vec<String> = self
            .shared
            .sessions
            .write()
            .await
            .drain()
            .map(|(id, _)| id)
            .collect();
        self.shared.clear_suppressed();
        if !stale_session_ids.is_empty() {
            let mut repair = self.shared.read_repair.lock().await;
            let mut normalizer = self.shared.plan_normalizer.lock().await;
            for session_id in &stale_session_ids {
                repair.reset_session(session_id);
                normalizer.reset_session(session_id);
            }
        }
        if had_existing || !stale_session_ids.is_empty() {
            for session_id in stale_session_ids {
                self.shared.emit(AcpManagerEvent::SessionUpdate {
                    session_id,
                    update: serde_json::json!({
                        "sessionUpdate": "notice",
                        "level": "warning",
                        "code": "runtime_respawned",
                        "message": format!(
                            "{} runtime respawned after exiting; prior in-memory session state and pending prompts were cleared.",
                            self.descriptor.display_name
                        ),
                    }),
                });
            }
        }

        self.pump.spawn(&client, &self.shared).await;
        self.verified_ready.store(true, Ordering::Release);
        let ret = Arc::clone(&client);
        *live_guard = Some(GenericLiveRuntime {
            client,
            _runtime: runtime,
        });
        Ok(ret)
    }

    async fn handle_prompt_error(
        &self,
        session_id: &str,
        err: AcpError,
    ) -> Result<AcpPromptOutcome> {
        self.shared.clear_pending_for_session(session_id).await;
        if let AcpError::Agent { code, message, .. } = &err
            && is_sign_in_required_rpc(*code, message)
        {
            self.verified_ready.store(false, Ordering::Release);
            let fail = TurnOutcomeClassification {
                kind: TurnFailureKind::AuthRequired,
                message: self.descriptor.login_command.as_ref().map_or_else(
                    || message.clone(),
                    |cmd| format!("{message} (sign in via `{cmd}`)"),
                ),
                code: Some("AUTH_REQUIRED".to_owned()),
                retryable: false,
                reset_at: None,
                verification_url: None,
                disposition: SessionDisposition::Reusable,
                resume_with: None,
            };
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: session_id.to_owned(),
                failure: fail.clone(),
            });
            return Ok(AcpPromptOutcome {
                session_id: session_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken: false,
                failure: Some(fail),
                rotated_to_profile: None,
            });
        }
        if let Some(fail) = classify_prompt_rpc_error(&err) {
            self.shared.emit(AcpManagerEvent::TurnFailed {
                session_id: session_id.to_owned(),
                failure: fail.clone(),
            });
            return Ok(AcpPromptOutcome {
                session_id: session_id.to_owned(),
                stop_reason: "error".to_owned(),
                recovered_from_broken: false,
                failure: Some(fail),
                rotated_to_profile: None,
            });
        }
        Err(err)
    }
}

#[async_trait]
impl ExternalAgentDriver for GenericAcpDriver {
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
            canonical: self.canonical_vendor_slug(),
            name: self.descriptor.display_name.clone(),
            activation: Activation::Auto,
            package: self.descriptor.provider_id.clone(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            env: Vec::new(),
        }
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.discovered_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn has_signed_in_profile(&self) -> bool {
        self.verified_ready.load(Ordering::Acquire)
    }

    fn runtime_label(&self) -> &str {
        &self.descriptor.display_name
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
        let trimmed = reference.trim();
        let suffix = trimmed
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
        self.current_mcp_bridge()
            .is_some_and(|target| target.bridge_file.is_some() || target.server_url.is_some())
    }

    fn set_mcp_bridge(&self, target: Option<AcpMcpBridgeTarget>) {
        *self
            .mcp_bridge
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = target;
    }

    fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent> {
        self.shared.events_tx.subscribe()
    }

    async fn reemit_pending(&self, session_id: Option<&str>) -> usize {
        self.shared.reemit_pending_snapshots(session_id).await
    }

    async fn status(&self) -> ExternalAgentStatus {
        let cached = self
            .cached_binary
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let resolved = match cached {
            Some(entry) if entry.program.is_file() => Some(entry),
            _ => self.resolve_binary().await,
        };
        let Some(binary) = resolved else {
            return ExternalAgentStatus {
                descriptor: self.descriptor.clone(),
                availability: ExternalAgentAvailability::NotInstalled,
                installed: false,
                binary_path: None,
                installed_version: None,
                signed_in: false,
                active_profile_id: None,
                profile_count: 0,
                can_install: false,
                can_manage_profiles: false,
                can_refresh_usage: false,
                message: self.descriptor.install_hint.clone(),
            };
        };

        let min_version = self
            .descriptor
            .min_version
            .as_deref()
            .and_then(RuntimeVersion::parse);
        let is_live = self
            .live
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| !l.client.is_closed());
        let signed_in = is_live && self.verified_ready.load(Ordering::Acquire);

        let (availability, message) = match (binary.parsed_version, min_version) {
            (Some(found), Some(min)) if found < min => (
                ExternalAgentAvailability::TooOld,
                Some(format!(
                    "Found version {found}; version {min} or newer is required."
                )),
            ),
            _ if signed_in => (ExternalAgentAvailability::Ready, None),
            _ if self.descriptor.protocol != ExternalAgentProtocol::AcpV1 => (
                ExternalAgentAvailability::Unavailable,
                Some(format!(
                    "`{}` uses {:?}; an ACP v1 adapter is required for in-process driving.",
                    self.descriptor.id, self.descriptor.protocol
                )),
            ),
            _ => (
                ExternalAgentAvailability::AuthRequired,
                self.descriptor.login_command.as_ref().map(|cmd| {
                    format!(
                        "Binary detected; sign in via `{cmd}` to authenticate with the vendor CLI."
                    )
                }),
            ),
        };

        ExternalAgentStatus {
            descriptor: self.descriptor.clone(),
            availability,
            installed: true,
            binary_path: Some(binary.program.display().to_string()),
            installed_version: binary.version_string,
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
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client));
        let local = self.shared.sessions.read().await;
        if let Some(client) = client
            && client.capabilities().can_list_sessions()
        {
            let entries = client
                .list_sessions(cwd, None, DEFAULT_REQUEST_TIMEOUT)
                .await?
                .sessions;
            return Ok(entries
                .into_iter()
                .map(|entry| {
                    if let Some(existing) = local.get(&entry.session_id) {
                        existing.summary(&entry.session_id)
                    } else {
                        AcpSessionSummary {
                            session_id: entry.session_id,
                            cwd: PathBuf::from(entry.cwd),
                            mode_id: "default".to_owned(),
                            config_options: Vec::new(),
                            broken: false,
                            system_prompt_appended: false,
                        }
                    }
                })
                .collect());
        }
        Ok(local
            .iter()
            .filter(|(_, entry)| cwd.is_none_or(|dir| entry.cwd == dir))
            .map(|(id, entry)| entry.summary(id))
            .collect())
    }

    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        let abs_cwd = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        let client = self.ensure_connected(&abs_cwd).await?;
        let mcp_servers = self.build_session_mcp_servers(&abs_cwd, &policy);
        let attached_mcp_servers = extract_mcp_server_names(&mcp_servers);
        let normalized_append = system_append
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let resp = client
            .new_session_with_meta(&abs_cwd, mcp_servers, None, self.config.connect_timeout)
            .await
            .inspect_err(|err| {
                if let AcpError::Agent { code, message, .. } = err
                    && is_sign_in_required_rpc(*code, message)
                {
                    self.verified_ready.store(false, Ordering::Release);
                }
            })?;
        let requested_mode = mode_id.unwrap_or("default");
        let wire_mode = wire_session_mode(requested_mode);
        let _ = client
            .set_mode(&resp.session_id, wire_mode, DEFAULT_REQUEST_TIMEOUT)
            .await;

        let config_options = extract_config_options(resp.config_options.as_ref());
        self.record_discovered_config_options(&config_options);
        self.verified_ready.store(true, Ordering::Release);

        let entry = SessionEntry {
            cwd: abs_cwd,
            mode_id: requested_mode.to_owned(),
            system_prompt_append: normalized_append,
            config_options,
            broken: false,
            policy,
            system_prompt_appended: false,
            attached_mcp_servers,
        };
        let summary = entry.summary(&resp.session_id);
        self.shared
            .sessions
            .write()
            .await
            .insert(resp.session_id, entry);
        Ok(summary)
    }

    async fn prepare_chat_session(
        &self,
        req: &PrepareExternalSessionRequest,
    ) -> Result<(AcpSessionSummary, bool)> {
        let abs_cwd = tokio::fs::canonicalize(&req.cwd)
            .await
            .unwrap_or_else(|_| req.cwd.clone());
        let normalized_append = req
            .system_append
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let client = self.ensure_connected(&abs_cwd).await?;

        let existing_summary = if let Some(sid) = req
            .existing_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let entry_opt = self.shared.sessions.read().await.get(sid).cloned();
            if let Some(entry) = entry_opt {
                let policy_matches = entry.system_prompt_append.as_deref() == normalized_append
                    && entry.policy == req.policy;
                if !entry.broken && entry.cwd == abs_cwd && policy_matches {
                    Some(entry.summary(sid))
                } else {
                    let _ = self.close_session(sid).await;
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
            (
                self.new_session(
                    &abs_cwd,
                    req.session_mode.as_deref(),
                    normalized_append,
                    req.policy.clone(),
                )
                .await?,
                true,
            )
        };

        self.record_discovered_config_options(&summary.config_options);

        let (clean_id, inline_var) = normalize_provider_model_id(self.provider_id(), &req.model_id);
        let effective_variant = req
            .variant
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .or(inline_var);
        let changes = select_provider_model_configs(
            self.provider_id(),
            &summary.config_options,
            clean_id,
            effective_variant,
        );
        if changes.is_empty() {
            if !clean_id.is_empty()
                && let Err(err) = client
                    .set_model(&summary.session_id, clean_id, DEFAULT_REQUEST_TIMEOUT)
                    .await
            {
                tracing::debug!(
                    error = %err,
                    provider = %self.provider_id(),
                    model = %clean_id,
                    "session/set_model skipped"
                );
            }
        } else {
            for (config_id, value) in changes {
                match self
                    .set_session_config(&summary.session_id, &config_id, &value)
                    .await
                {
                    Ok(updated) => summary = updated,
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            provider = %self.provider_id(),
                            session_id = %summary.session_id,
                            config_id = %config_id,
                            value = %value,
                            "failed to apply ACP session config option"
                        );
                    }
                }
            }
            self.record_discovered_config_options(&summary.config_options);
        }

        Ok((summary, created_fresh))
    }

    async fn send_prompt(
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
        let client = self.ensure_connected(&entry.cwd).await?;
        self.shared
            .read_repair
            .lock()
            .await
            .reset_session(session_id);
        self.shared
            .plan_normalizer
            .lock()
            .await
            .reset_session(session_id);

        let blocks = prepare_prompt_blocks(client.capabilities(), text, attachments)?;
        let active_count = self.shared.enter_active_turn(session_id);
        let active_turn_guard = ActiveTurnGuard::new(&self.shared, session_id.to_owned());
        if active_count == 1 {
            self.shared.clear_pending_for_session(session_id).await;
        }
        let prompt_result = client
            .prompt_with_idle_timeout(session_id, blocks, self.config.prompt_idle_timeout, || {
                self.shared.has_pending_for_session(session_id)
            })
            .await;
        self.pump.flush(self.config.connect_timeout).await;
        drop(active_turn_guard);

        let resp = match prompt_result {
            Ok(resp) => resp,
            Err(err) => return self.handle_prompt_error(session_id, err).await,
        };

        self.verified_ready.store(true, Ordering::Release);
        self.shared.emit(AcpManagerEvent::TurnCompleted {
            session_id: session_id.to_owned(),
            stop_reason: resp.stop_reason.clone(),
        });
        Ok(AcpPromptOutcome {
            session_id: session_id.to_owned(),
            stop_reason: resp.stop_reason,
            recovered_from_broken: false,
            failure: None,
            rotated_to_profile: None,
        })
    }

    async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await?;
        let _ = client
            .connection()
            .wait_for_session_idle(session_id, CANCEL_SETTLE_TIMEOUT)
            .await;
        Ok(())
    }

    async fn close_session(&self, session_id: &str) -> Result<()> {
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

    async fn set_session_config(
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

    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        let mut sessions = self.shared.sessions.write().await;
        let Some(entry) = sessions.get_mut(session_id) else {
            return Err(AcpError::InvalidParams(format!(
                "unknown ACP session '{session_id}'"
            )));
        };
        mode_id.clone_into(&mut entry.mode_id);
        Ok(entry.summary(session_id))
    }

    async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        reply_permission_shared(&self.shared, request_id, option_id).await
    }

    async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        reply_question_shared(&self.shared, request_id, answers).await
    }

    async fn shutdown(&self) {
        self.shared.clear_all_pending().await;
        self.pump.stop().await;
        let live = self.live.lock().await.take();
        if let Some(live) = live {
            match Arc::try_unwrap(live.client) {
                Ok(client) => client.shutdown().await,
                Err(shared) => shared.close().await,
            }
        }
        self.shared.sessions.write().await.clear();
        self.shared.clear_suppressed();
        self.verified_ready.store(false, Ordering::Release);
    }
}
