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
    /// Explicit executable path override (takes precedence over managed and `PATH` discovery).
    pub configured_binary: Option<PathBuf>,
    /// Optional shared lifecycle manager providing managed installs and isolated profiles.
    pub lifecycle: Option<Arc<super::lifecycle::ExternalAgentLifecycleManager>>,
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
            lifecycle: None,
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
    generation: u64,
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
        let managed = self
            .config
            .lifecycle
            .as_ref()
            .and_then(|lc| lc.resolve_managed_binary(&self.descriptor.id, &self.descriptor.binary_names))
            .map(|(path, _)| path);
        let names = self.descriptor.binary_names.clone();
        let found = tokio::task::spawn_blocking(move || {
            if let Some(path) = configured
                && path.is_file()
            {
                return Some((path, RuntimeSource::Configured));
            }
            if let Some(path) = managed
                && path.is_file()
            {
                return Some((path, RuntimeSource::Managed));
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
        .await
        .map(|raw| super::lifecycle::normalize_version_banner(&raw));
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
        let current_gen = self
            .config
            .lifecycle
            .as_ref()
            .map_or(0, |lc| lc.runtime_generation(&self.descriptor.id));
        let mut live_guard = self.live.lock().await;
        if let Some(existing) = live_guard.as_ref()
            && !existing.client.is_closed()
            && existing.generation == current_gen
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
        let mut spawn_env = self.config.extra_env.clone();
        if let Some(lc) = &self.config.lifecycle {
            for (k, v) in lc.active_isolated_env(&self.descriptor.id) {
                spawn_env.push((k, v));
            }
        }
        let process = RuntimeProcess::spawn_with_args_and_strip(
            &runtime,
            cwd,
            &args,
            &spawn_env,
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
            generation: current_gen,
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
