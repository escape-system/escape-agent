//! Native `OpenAI` Codex app-server driver.
//!
//! Codex subscriptions authenticate inside the official `codex` CLI. This driver
//! speaks the app-server JSON-RPC protocol (`initialize`, `account/read`,
//! `model/list`, `thread/start`, `turn/start`) and never reads Codex token files.

mod driver;
mod events;
mod probe;
mod rpc;
mod session;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use escape_llm::{ModelInfo, Variant};
use escape_types::{CODEX_ACP_PROVIDER_ID, ExternalAgentDescriptor};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, broadcast};

use super::super::discovery::{AntigravityRuntime, RuntimeSource, RuntimeVersion, which};
use super::super::error::{AcpError, Result};
use super::super::manager::{AcpManagerEvent, AcpSessionPolicy, PendingPermissionSnapshot};
use super::super::outcome::TurnOutcomeClassification;
use super::super::process::RuntimeProcess;
use super::registry::builtin_external_agents;
use probe::ProbeState;
use rpc::{
    CodexLive, REQUEST_TIMEOUT, notify_on, request_on, request_on_with_timeout, spawn_reader,
};

const EVENT_CAPACITY: usize = 256;
const CLIENT_NAME: &str = "escape-agent";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Driver for the official `codex app-server` runtime.
pub struct CodexAppServerDriver {
    descriptor: ExternalAgentDescriptor,
    configured_binary: Option<PathBuf>,
    live: AsyncMutex<Option<CodexLive>>,
    probe_state: AsyncMutex<ProbeState>,
    sessions: AsyncMutex<HashMap<String, CodexSession>>,
    pending_permissions: Arc<AsyncMutex<HashMap<String, PendingCodexPermission>>>,
    last_turn_errors: Arc<AsyncMutex<HashMap<String, TurnOutcomeClassification>>>,
    permission_seq: Arc<AtomicU64>,
    models: RwLock<Vec<ModelInfo>>,
    signed_in: AtomicBool,
    events: broadcast::Sender<AcpManagerEvent>,
}

#[derive(Clone)]
struct CodexSession {
    cwd: PathBuf,
    mode_id: String,
    model_id: String,
    variant: Option<String>,
    system_append: Option<String>,
    policy: AcpSessionPolicy,
    active_turn: Option<String>,
}

struct PendingCodexPermission {
    rpc_id: Value,
    session_id: String,
    snapshot: PendingPermissionSnapshot,
}

impl std::fmt::Debug for CodexAppServerDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexAppServerDriver")
            .field("signed_in", &self.signed_in.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl CodexAppServerDriver {
    /// Creates a Codex driver. `configured_binary` overrides `PATH` discovery.
    #[must_use]
    pub fn new(configured_binary: Option<PathBuf>) -> Self {
        let descriptor = builtin_external_agents()
            .into_iter()
            .find(|item| item.id == CODEX_ACP_PROVIDER_ID)
            .unwrap_or_else(|| ExternalAgentDescriptor {
                id: CODEX_ACP_PROVIDER_ID.to_owned(),
                provider_id: CODEX_ACP_PROVIDER_ID.to_owned(),
                display_name: "OpenAI Codex".to_owned(),
                vendor: "OpenAI".to_owned(),
                kind: escape_types::ExternalAgentKind::Codex,
                protocol: escape_types::ExternalAgentProtocol::CodexAppServer,
                description: "Official OpenAI Codex CLI app-server.".to_owned(),
                binary_names: vec!["codex".to_owned()],
                default_args: vec!["app-server".to_owned()],
                registry_id: None,
                min_version: None,
                recommended_version: None,
                install_hint: Some("Install the official OpenAI Codex CLI (`codex`).".to_owned()),
                login_command: Some("codex login".to_owned()),
                docs_url: Some("https://developers.openai.com/codex".to_owned()),
                tos_safe: true,
                control_plane_route: format!("/api/agents/{CODEX_ACP_PROVIDER_ID}"),
                subscription_plans: Vec::new(),
                auth_methods: Vec::new(),
            });
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            descriptor,
            configured_binary,
            live: AsyncMutex::new(None),
            probe_state: AsyncMutex::new(ProbeState::default()),
            sessions: AsyncMutex::new(HashMap::new()),
            pending_permissions: Arc::new(AsyncMutex::new(HashMap::new())),
            last_turn_errors: Arc::new(AsyncMutex::new(HashMap::new())),
            permission_seq: Arc::new(AtomicU64::new(1)),
            models: RwLock::new(Vec::new()),
            signed_in: AtomicBool::new(false),
            events,
        }
    }

    fn resolve_binary(&self) -> Option<PathBuf> {
        if let Some(path) = &self.configured_binary
            && path.is_file()
        {
            return Some(path.clone());
        }
        self.descriptor
            .binary_names
            .iter()
            .find_map(|name| which(name))
    }

    pub(super) async fn is_live_connected(&self) -> bool {
        self.live
            .lock()
            .await
            .as_ref()
            .is_some_and(|item| !item.reader.is_finished())
    }

    async fn ensure_live(&self, cwd: &Path) -> Result<()> {
        self.ensure_live_with_timeout(cwd, REQUEST_TIMEOUT).await
    }

    async fn ensure_live_with_timeout(&self, cwd: &Path, timeout: Duration) -> Result<()> {
        let mut live = self.live.lock().await;
        // Reuse the live app-server across threads/cwds because `thread/start`
        // takes the per-thread `cwd`; tearing down the process would kill other
        // active threads.
        if live.as_ref().is_some_and(|item| !item.reader.is_finished()) {
            return Ok(());
        }
        if let Some(existing) = live.take() {
            abort_and_shutdown(existing).await;
            self.pending_permissions.lock().await.clear();
            self.sessions.lock().await.clear();
            self.last_turn_errors.lock().await.clear();
        }
        let program = self
            .resolve_binary()
            .ok_or_else(|| self.not_installed_error())?;
        let runtime = AntigravityRuntime {
            program,
            source: RuntimeSource::Path,
            version: RuntimeVersion::new(0, 0, 0),
        };
        let mut process =
            RuntimeProcess::spawn_with_args(&runtime, cwd, &self.descriptor.default_args, &[])?;
        let stdin = process
            .take_stdin()
            .ok_or_else(|| AcpError::Protocol("codex app-server stdin unavailable".to_owned()))?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| AcpError::Protocol("codex app-server stdout unavailable".to_owned()))?;
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let reader = spawn_reader(
            stdout,
            Arc::clone(&pending),
            self.events.clone(),
            Arc::clone(&self.pending_permissions),
            Arc::clone(&self.last_turn_errors),
            Arc::clone(&self.permission_seq),
        );
        let connected = CodexLive {
            process,
            stdin: Arc::new(AsyncMutex::new(stdin)),
            pending,
            next_id: AtomicU64::new(1),
            reader,
        };
        if let Err(err) = request_on_with_timeout(
            &connected,
            "initialize",
            json!({
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "title": "Escape Agent",
                    "version": CLIENT_VERSION,
                },
                "capabilities": { "experimentalApi": true },
            }),
            timeout,
        )
        .await
        {
            abort_and_shutdown(connected).await;
            return Err(err);
        }
        if let Err(err) = notify_on(&connected, "initialized", Value::Null).await {
            abort_and_shutdown(connected).await;
            return Err(err);
        }
        let account =
            match request_on_with_timeout(&connected, "account/read", json!({}), timeout).await {
                Ok(account) => account,
                Err(err) => {
                    abort_and_shutdown(connected).await;
                    return Err(err);
                }
            };
        let signed_in = account.get("account").is_some_and(|value| !value.is_null());
        self.signed_in.store(signed_in, Ordering::Release);
        if !signed_in && account.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true) {
            self.models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            abort_and_shutdown(connected).await;
            return Err(AcpError::AuthRequired {
                message: "Codex is installed; sign in with `codex login`.".to_owned(),
            });
        }
        if let Ok(models) =
            request_on_with_timeout(&connected, "model/list", json!({}), timeout).await
        {
            *self
                .models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = parse_codex_models(&models);
        }
        *live = Some(connected);
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let live = self.live.lock().await;
        let live = live
            .as_ref()
            .ok_or_else(|| AcpError::Protocol("codex app-server is not connected".to_owned()))?;
        request_on(live, method, params).await
    }
}

async fn abort_and_shutdown(live: CodexLive) {
    live.reader.abort();
    live.process.shutdown().await;
}

fn parse_codex_models(payload: &Value) -> Vec<ModelInfo> {
    let rows = payload
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    rows.into_iter()
        .filter_map(|row| {
            let id = row
                .get("id")
                .or_else(|| row.get("model"))
                .and_then(Value::as_str)?
                .trim();
            if id.is_empty() {
                return None;
            }
            let mut info = ModelInfo::default_for(CODEX_ACP_PROVIDER_ID, id);
            if let Some(name) = row.get("displayName").and_then(Value::as_str) {
                info.name = escape_llm::SharedStr::intern(name);
            }
            if let Some(efforts) = row
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
            {
                let variants: Vec<Variant> = efforts
                    .iter()
                    .filter_map(|entry| {
                        entry
                            .get("reasoningEffort")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|effort| Variant {
                                id: escape_llm::SharedStr::intern(effort),
                                ..Variant::default()
                            })
                    })
                    .collect();
                if !variants.is_empty() {
                    info.variants = Arc::new(variants);
                }
            }
            Some(info)
        })
        .collect()
}
