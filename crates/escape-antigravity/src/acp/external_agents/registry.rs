//! Declarative catalog and honest discovery probes for external
//! subscription-backed coding agent runtimes (official ACP & vendor CLIs).
//!
//! Every entry delegates authentication and execution strictly to the official
//! vendor CLI binary; this module never reads, scrapes, or replays vendor OAuth
//! tokens from user home directories.

use std::path::Path;
use std::time::Duration;

use escape_types::{
    ANTIGRAVITY_ACP_PROVIDER_ID, CLAUDE_ACP_PROVIDER_ID, CODEX_ACP_PROVIDER_ID,
    COPILOT_ACP_PROVIDER_ID, ExternalAgentAuthDescriptor, ExternalAgentAuthKind,
    ExternalAgentAvailability, ExternalAgentDescriptor, ExternalAgentKind, ExternalAgentProtocol,
    ExternalAgentStatus, GEMINI_CLI_ACP_PROVIDER_ID, GOOSE_ACP_PROVIDER_ID, KIRO_ACP_PROVIDER_ID,
};
use futures_util::future::join_all;
use serde_json::Value;

use super::super::discovery::{
    MIN_RUNTIME, RECOMMENDED_RUNTIME, RuntimeVersion, probe_version_string, which,
};
use super::super::error::AcpError;
use super::super::install::{InstallPhase, registry_target};
use super::super::manager::AntigravityAcpManager;
use super::super::profile::AntigravityAuthMethod;

const EXTERNAL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Single source of truth for Antigravity ACP authentication methods.
///
/// Reused by both [`builtin_external_agents`] and `escape-server`'s integration
/// registry so `oauth-business` and `agent-platform` stay in sync everywhere.
#[must_use]
pub fn antigravity_auth_methods() -> Vec<ExternalAgentAuthDescriptor> {
    vec![
        ExternalAgentAuthDescriptor {
            id: AntigravityAuthMethod::OAuthPersonal.as_str().to_owned(),
            kind: ExternalAgentAuthKind::OAuthBrowser,
            label: AntigravityAuthMethod::OAuthPersonal.label().to_owned(),
            uses_browser: true,
            requires_gcp_project: false,
            description: Some(
                "Sign in with a personal Google account inside an isolated `agy acp` profile."
                    .to_owned(),
            ),
        },
        ExternalAgentAuthDescriptor {
            id: AntigravityAuthMethod::OAuthBusiness.as_str().to_owned(),
            kind: ExternalAgentAuthKind::OAuthBrowser,
            label: AntigravityAuthMethod::OAuthBusiness.label().to_owned(),
            uses_browser: true,
            requires_gcp_project: true,
            description: Some(
                "Sign in with Gemini Enterprise / Workspace credentials (requires GCP project and location)."
                    .to_owned(),
            ),
        },
        ExternalAgentAuthDescriptor {
            id: AntigravityAuthMethod::AgentPlatform.as_str().to_owned(),
            kind: ExternalAgentAuthKind::AgentPlatform,
            label: AntigravityAuthMethod::AgentPlatform.label().to_owned(),
            uses_browser: false,
            requires_gcp_project: true,
            description: Some(
                "Authenticate via Agent Platform / Vertex AI using a GCP project and location or API key."
                    .to_owned(),
            ),
        },
        ExternalAgentAuthDescriptor {
            id: AntigravityAuthMethod::GeminiApiKey.as_str().to_owned(),
            kind: ExternalAgentAuthKind::ApiKey,
            label: AntigravityAuthMethod::GeminiApiKey.label().to_owned(),
            uses_browser: false,
            requires_gcp_project: false,
            description: Some(
                "Pass an in-memory `GEMINI_API_KEY` into the official `agy acp` runtime."
                    .to_owned(),
            ),
        },
    ]
}

/// Built-in catalog of ToS-safe subscription-backed CLI/ACP runtimes.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn builtin_external_agents() -> Vec<ExternalAgentDescriptor> {
    vec![
        ExternalAgentDescriptor {
            id: ANTIGRAVITY_ACP_PROVIDER_ID.to_owned(),
            provider_id: ANTIGRAVITY_ACP_PROVIDER_ID.to_owned(),
            display_name: "Antigravity (ACP)".to_owned(),
            vendor: "Google".to_owned(),
            kind: ExternalAgentKind::Antigravity,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official Google `agy acp` runtime with isolated multi-profile OAuth, managed install, and quota reporting.".to_owned(),
            binary_names: vec!["agy".to_owned()],
            default_args: vec!["acp".to_owned()],
            registry_id: Some("antigravity-acp".to_owned()),
            min_version: Some(MIN_RUNTIME.to_string()),
            recommended_version: Some(RECOMMENDED_RUNTIME.to_string()),
            install_hint: Some("Install the official Antigravity CLI (`agy`) or use Escape Agent's managed installer.".to_owned()),
            login_command: Some("agy acp --login".to_owned()),
            docs_url: Some("https://agentclientprotocol.com/".to_owned()),
            tos_safe: true,
            control_plane_route: "/api/antigravity/acp".to_owned(),
            subscription_plans: vec![
                "Google AI Pro".to_owned(),
                "Google AI Ultra".to_owned(),
                "Gemini Enterprise".to_owned(),
            ],
            auth_methods: antigravity_auth_methods(),
        },
        ExternalAgentDescriptor {
            id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
            provider_id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
            display_name: "Claude Code (ACP)".to_owned(),
            vendor: "Anthropic".to_owned(),
            kind: ExternalAgentKind::ClaudeCode,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official Claude Code ACP adapter (`claude-agent-acp`) delegating auth to your local Claude CLI login.".to_owned(),
            binary_names: vec!["claude-agent-acp".to_owned(), "claude".to_owned()],
            default_args: Vec::new(),
            registry_id: Some("claude-agent-acp".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install `claude-agent-acp` (or the official Claude Code CLI) from Anthropic / ACP Registry.".to_owned()),
            login_command: Some("claude login".to_owned()),
            docs_url: Some("https://docs.anthropic.com/en/docs/claude-code".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{CLAUDE_ACP_PROVIDER_ID}"),
            subscription_plans: vec!["Claude Pro".to_owned(), "Claude Max".to_owned()],
            auth_methods: vec![
                ExternalAgentAuthDescriptor {
                    id: "cli-login".to_owned(),
                    kind: ExternalAgentAuthKind::CliLogin,
                    label: "Claude CLI login".to_owned(),
                    uses_browser: true,
                    requires_gcp_project: false,
                    description: Some("Authenticate directly through `claude login` using your Claude Pro or Max subscription.".to_owned()),
                },
                ExternalAgentAuthDescriptor {
                    id: "anthropic-api-key".to_owned(),
                    kind: ExternalAgentAuthKind::EnvKey,
                    label: "ANTHROPIC_API_KEY".to_owned(),
                    uses_browser: false,
                    requires_gcp_project: false,
                    description: Some("Use an Anthropic API key configured in the official CLI environment.".to_owned()),
                },
            ],
        },
        ExternalAgentDescriptor {
            id: CODEX_ACP_PROVIDER_ID.to_owned(),
            provider_id: CODEX_ACP_PROVIDER_ID.to_owned(),
            display_name: "OpenAI Codex".to_owned(),
            vendor: "OpenAI".to_owned(),
            kind: ExternalAgentKind::Codex,
            protocol: ExternalAgentProtocol::CodexAppServer,
            description: "Official OpenAI Codex CLI app-server (`codex app-server`) or `codex-acp` adapter using your local Codex login.".to_owned(),
            binary_names: vec!["codex-acp".to_owned(), "codex".to_owned()],
            default_args: vec!["app-server".to_owned()],
            registry_id: Some("codex-acp".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install `codex-acp` or the official OpenAI Codex CLI (`codex`).".to_owned()),
            login_command: Some("codex login".to_owned()),
            docs_url: Some("https://developers.openai.com/codex".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{CODEX_ACP_PROVIDER_ID}"),
            subscription_plans: vec!["ChatGPT Plus".to_owned(), "ChatGPT Pro".to_owned()],
            auth_methods: vec![
                ExternalAgentAuthDescriptor {
                    id: "cli-login".to_owned(),
                    kind: ExternalAgentAuthKind::CliLogin,
                    label: "Codex CLI login".to_owned(),
                    uses_browser: true,
                    requires_gcp_project: false,
                    description: Some("Sign in via `codex login` with your ChatGPT Plus or Pro account.".to_owned()),
                },
                ExternalAgentAuthDescriptor {
                    id: "openai-api-key".to_owned(),
                    kind: ExternalAgentAuthKind::EnvKey,
                    label: "OPENAI_API_KEY".to_owned(),
                    uses_browser: false,
                    requires_gcp_project: false,
                    description: Some("Use an OpenAI API key configured in the official CLI environment.".to_owned()),
                },
            ],
        },
        ExternalAgentDescriptor {
            id: GEMINI_CLI_ACP_PROVIDER_ID.to_owned(),
            provider_id: GEMINI_CLI_ACP_PROVIDER_ID.to_owned(),
            display_name: "Gemini CLI (ACP)".to_owned(),
            vendor: "Google".to_owned(),
            kind: ExternalAgentKind::GeminiCli,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official Google Gemini CLI speaking ACP (`gemini --experimental-acp`) with its own local login.".to_owned(),
            binary_names: vec!["gemini".to_owned()],
            default_args: vec!["--experimental-acp".to_owned()],
            registry_id: Some("gemini".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install the official `@google/gemini-cli` package.".to_owned()),
            login_command: Some("gemini".to_owned()),
            docs_url: Some("https://github.com/google-gemini/gemini-cli".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{GEMINI_CLI_ACP_PROVIDER_ID}"),
            subscription_plans: vec![
                "Google AI Pro".to_owned(),
                "Google AI Ultra".to_owned(),
                "Google account".to_owned(),
            ],
            auth_methods: vec![
                ExternalAgentAuthDescriptor {
                    id: "cli-login".to_owned(),
                    kind: ExternalAgentAuthKind::OAuthBrowser,
                    label: "Google account (Gemini CLI)".to_owned(),
                    uses_browser: true,
                    requires_gcp_project: false,
                    description: Some("Authenticate interactively inside the official `gemini` CLI.".to_owned()),
                },
                ExternalAgentAuthDescriptor {
                    id: "gemini-api-key".to_owned(),
                    kind: ExternalAgentAuthKind::EnvKey,
                    label: "GEMINI_API_KEY".to_owned(),
                    uses_browser: false,
                    requires_gcp_project: false,
                    description: Some("Use a Gemini API key configured in the official CLI environment.".to_owned()),
                },
            ],
        },
        ExternalAgentDescriptor {
            id: COPILOT_ACP_PROVIDER_ID.to_owned(),
            provider_id: COPILOT_ACP_PROVIDER_ID.to_owned(),
            display_name: "GitHub Copilot (ACP)".to_owned(),
            vendor: "GitHub".to_owned(),
            kind: ExternalAgentKind::Copilot,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official GitHub Copilot CLI ACP mode (`copilot --acp`) using your GitHub Copilot subscription.".to_owned(),
            binary_names: vec!["copilot".to_owned()],
            default_args: vec!["--acp".to_owned()],
            registry_id: Some("github-copilot".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install the official GitHub Copilot CLI (`copilot`).".to_owned()),
            login_command: Some("copilot login".to_owned()),
            docs_url: Some("https://github.com/features/copilot/cli".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{COPILOT_ACP_PROVIDER_ID}"),
            subscription_plans: vec![
                "GitHub Copilot Individual".to_owned(),
                "GitHub Copilot Business".to_owned(),
                "GitHub Copilot Enterprise".to_owned(),
            ],
            auth_methods: vec![ExternalAgentAuthDescriptor {
                id: "device-code".to_owned(),
                kind: ExternalAgentAuthKind::DeviceCode,
                label: "GitHub CLI login".to_owned(),
                uses_browser: true,
                requires_gcp_project: false,
                description: Some("Authenticate with your GitHub account via `copilot login`.".to_owned()),
            }],
        },
        ExternalAgentDescriptor {
            id: KIRO_ACP_PROVIDER_ID.to_owned(),
            provider_id: KIRO_ACP_PROVIDER_ID.to_owned(),
            display_name: "Kiro CLI (ACP)".to_owned(),
            vendor: "Amazon / Kiro".to_owned(),
            kind: ExternalAgentKind::Kiro,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official Kiro CLI ACP runtime (`kiro-cli acp`) delegating auth to your Kiro CLI session.".to_owned(),
            binary_names: vec!["kiro-cli".to_owned()],
            default_args: vec!["acp".to_owned()],
            registry_id: Some("kiro".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install the official Kiro CLI (`kiro-cli`).".to_owned()),
            login_command: Some("kiro-cli login".to_owned()),
            docs_url: Some("https://kiro.dev/docs/cli/".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{KIRO_ACP_PROVIDER_ID}"),
            subscription_plans: vec![
                "Kiro Free".to_owned(),
                "Kiro Pro".to_owned(),
                "Kiro Pro+".to_owned(),
            ],
            auth_methods: vec![ExternalAgentAuthDescriptor {
                id: "cli-login".to_owned(),
                kind: ExternalAgentAuthKind::CliLogin,
                label: "Kiro CLI login".to_owned(),
                uses_browser: true,
                requires_gcp_project: false,
                description: Some("Sign in through `kiro-cli login` with your Kiro subscription.".to_owned()),
            }],
        },
        ExternalAgentDescriptor {
            id: GOOSE_ACP_PROVIDER_ID.to_owned(),
            provider_id: GOOSE_ACP_PROVIDER_ID.to_owned(),
            display_name: "Goose CLI (ACP)".to_owned(),
            vendor: "Block".to_owned(),
            kind: ExternalAgentKind::Goose,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Official Goose CLI ACP runtime (`goose acp`) using your locally configured provider.".to_owned(),
            binary_names: vec!["goose".to_owned()],
            default_args: vec!["acp".to_owned()],
            registry_id: Some("goose".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install the official Goose CLI (`goose`).".to_owned()),
            login_command: Some("goose configure".to_owned()),
            docs_url: Some("https://block.github.io/goose/".to_owned()),
            tos_safe: true,
            control_plane_route: format!("/api/agents/{GOOSE_ACP_PROVIDER_ID}"),
            subscription_plans: vec!["Configured provider via Goose CLI".to_owned()],
            auth_methods: vec![ExternalAgentAuthDescriptor {
                id: "cli-configure".to_owned(),
                kind: ExternalAgentAuthKind::CliLogin,
                label: "Goose configure".to_owned(),
                uses_browser: false,
                requires_gcp_project: false,
                description: Some("Configure provider credentials directly via `goose configure`.".to_owned()),
            }],
        },
    ]
}

/// Parses arbitrary external agents from an official ACP Registry JSON payload.
///
/// Only HTTPS documentation and binary archive URLs are accepted; entries with
/// malformed IDs, unsafe binary command paths, or non-HTTPS binary archive URLs
/// are skipped cleanly.
#[must_use]
pub fn parse_acp_registry_descriptors(registry_json: &Value) -> Vec<ExternalAgentDescriptor> {
    let Some(agents) = registry_json.get("agents").and_then(Value::as_array) else {
        return Vec::new();
    };
    let current_target = registry_target(
        std::env::consts::OS,
        std::env::consts::ARCH,
        super::super::install::host_is_musl(),
    );
    let mut out = Vec::new();
    for agent in agents {
        let Some(id) = agent
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| is_safe_registry_id(id))
        else {
            continue;
        };
        let display_name = agent
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let description = agent
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("External ACP Registry agent.")
            .to_owned();
        let vendor = agent
            .get("vendor")
            .or_else(|| agent.get("author"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ACP Registry")
            .to_owned();
        let docs_url = ["website", "docs", "repository"]
            .iter()
            .find_map(|key| agent.get(*key).and_then(Value::as_str))
            .and_then(validate_https_url);
        let recommended_version = agent
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);

        let Some((binary_names, default_args)) =
            extract_registry_binary(agent, current_target.as_deref())
        else {
            continue;
        };

        out.push(ExternalAgentDescriptor {
            id: id.to_owned(),
            provider_id: id.to_owned(),
            display_name,
            vendor,
            kind: ExternalAgentKind::Registry,
            protocol: ExternalAgentProtocol::AcpV1,
            description,
            binary_names,
            default_args,
            registry_id: Some(id.to_owned()),
            min_version: None,
            recommended_version,
            install_hint: Some(format!("Install `{id}` from the official ACP Registry.")),
            login_command: None,
            docs_url,
            tos_safe: true,
            control_plane_route: format!("/api/agents/{id}"),
            subscription_plans: vec!["Official vendor login".to_owned()],
            auth_methods: vec![ExternalAgentAuthDescriptor {
                id: "cli-login".to_owned(),
                kind: ExternalAgentAuthKind::CliLogin,
                label: "Vendor CLI login".to_owned(),
                uses_browser: false,
                requires_gcp_project: false,
                description: Some(
                    "Authenticate directly through the official agent binary.".to_owned(),
                ),
            }],
        });
    }
    out
}

/// Probes one external agent honestly without reading third-party OAuth tokens.
///
/// For `antigravity-acp`, delegates directly to the live
/// [`AntigravityAcpManager::status`] snapshot when supplied. For all other
/// runtimes, checks `PATH` and runs a bounded, clean-env `--version` probe via
/// `spawn_blocking`, reporting `AuthRequired` when installed because vendor
/// login state is intentionally never scraped.
pub async fn probe_external_agent(
    descriptor: ExternalAgentDescriptor,
    antigravity_manager: Option<&AntigravityAcpManager>,
    user_home: Option<&Path>,
) -> ExternalAgentStatus {
    // ToS-safe boundary: never inspect or scrape vendor credential files in `user_home`.
    let _ = user_home;

    if descriptor.id == ANTIGRAVITY_ACP_PROVIDER_ID
        && let Some(mgr) = antigravity_manager
    {
        return probe_antigravity_from_manager(descriptor, mgr).await;
    }

    let names = descriptor.binary_names.clone();
    let found_path = tokio::task::spawn_blocking(move || names.into_iter().find_map(|n| which(&n)))
        .await
        .ok()
        .flatten();

    let Some(binary_path) = found_path else {
        return ExternalAgentStatus {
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
            message: descriptor.install_hint.clone(),
            descriptor,
        };
    };

    let installed_version = probe_version_string(&binary_path, EXTERNAL_PROBE_TIMEOUT).await;
    let parsed_version = installed_version.as_deref().and_then(RuntimeVersion::parse);
    let min_version = descriptor
        .min_version
        .as_deref()
        .and_then(RuntimeVersion::parse);

    let (availability, message) = match (parsed_version, min_version) {
        (Some(found), Some(min)) if found < min => (
            ExternalAgentAvailability::TooOld,
            Some(format!(
                "Found version {found}; version {min} or newer is required."
            )),
        ),
        _ => (
            ExternalAgentAvailability::AuthRequired,
            descriptor.login_command.as_ref().map(|cmd| {
                format!("Binary detected; sign in via `{cmd}` to authenticate with the vendor CLI.")
            }),
        ),
    };

    ExternalAgentStatus {
        descriptor,
        availability,
        installed: true,
        binary_path: Some(binary_path.display().to_string()),
        installed_version,
        signed_in: false,
        active_profile_id: None,
        profile_count: 0,
        can_install: false,
        can_manage_profiles: false,
        can_refresh_usage: false,
        message,
    }
}

/// Concurrently discovers live availability for every built-in external agent.
pub async fn discover_external_agents(
    antigravity_manager: Option<&AntigravityAcpManager>,
    user_home: Option<&Path>,
) -> Vec<ExternalAgentStatus> {
    let futures = builtin_external_agents()
        .into_iter()
        .map(|desc| probe_external_agent(desc, antigravity_manager, user_home));
    join_all(futures).await
}

pub(super) async fn probe_antigravity_from_manager(
    descriptor: ExternalAgentDescriptor,
    mgr: &AntigravityAcpManager,
) -> ExternalAgentStatus {
    let st = mgr.status().await;
    let (availability, message) = if st.available && st.signed_in {
        (ExternalAgentAvailability::Ready, None)
    } else if st.available {
        (
            ExternalAgentAvailability::AuthRequired,
            Some("Antigravity CLI is ready; sign in to connect an isolated profile.".to_owned()),
        )
    } else if matches!(st.install.phase, InstallPhase::Failed) {
        (ExternalAgentAvailability::Error, st.install.error.clone())
    } else {
        match mgr.resolve_runtime().await {
            Err(AcpError::RuntimeTooOld { found, minimum }) => (
                ExternalAgentAvailability::TooOld,
                Some(format!(
                    "Found `agy` {found}; version {minimum} or newer is required."
                )),
            ),
            Err(err) => (
                ExternalAgentAvailability::NotInstalled,
                Some(err.to_string()),
            ),
            Ok(_) => (ExternalAgentAvailability::Unavailable, None),
        }
    };

    ExternalAgentStatus {
        descriptor,
        availability,
        installed: st.available,
        binary_path: st.executable.map(|p| p.display().to_string()),
        installed_version: st.version,
        signed_in: st.signed_in,
        active_profile_id: Some(st.active_profile_id),
        profile_count: st.profiles.len(),
        can_install: st.install.supported,
        can_manage_profiles: true,
        can_refresh_usage: true,
        message,
    }
}

fn is_safe_registry_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).ok()?;
    (parsed.scheme() == "https" && parsed.host_str().is_some()).then(|| trimmed.to_owned())
}

fn extract_registry_binary(
    agent: &Value,
    preferred_target: Option<&str>,
) -> Option<(Vec<String>, Vec<String>)> {
    let binaries = agent
        .get("distribution")
        .and_then(|d| d.get("binary"))
        .and_then(Value::as_object)?;
    let entry = preferred_target
        .and_then(|target| binaries.get(target))
        .or_else(|| binaries.values().next())?;
    let archive = entry.get("archive").and_then(Value::as_str)?;
    validate_https_url(archive)?;
    let cmd_raw = entry
        .get("cmd")
        .and_then(Value::as_str)?
        .trim()
        .trim_start_matches("./");
    if cmd_raw.is_empty()
        || cmd_raw.contains("..")
        || cmd_raw.starts_with('/')
        || cmd_raw.starts_with('\\')
    {
        return None;
    }
    let file_name = Path::new(cmd_raw)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())?;
    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some((vec![file_name.to_owned()], args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::AntigravityAcpConfig;
    use serde_json::json;

    #[test]
    fn builtin_catalog_contains_all_major_agents_and_auth_methods() {
        let agents = builtin_external_agents();
        let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                ANTIGRAVITY_ACP_PROVIDER_ID,
                CLAUDE_ACP_PROVIDER_ID,
                CODEX_ACP_PROVIDER_ID,
                GEMINI_CLI_ACP_PROVIDER_ID,
                COPILOT_ACP_PROVIDER_ID,
                KIRO_ACP_PROVIDER_ID,
                GOOSE_ACP_PROVIDER_ID,
            ]
        );
        assert!(agents.iter().all(|a| a.tos_safe));

        let agy_auth_ids: Vec<String> = antigravity_auth_methods()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(
            agy_auth_ids.iter().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "oauth-personal",
                "oauth-business",
                "agent-platform",
                "gemini-api-key",
            ]
        );
    }

    #[test]
    fn parse_registry_descriptors_enforces_https_and_safe_paths() {
        let target = registry_target(
            std::env::consts::OS,
            std::env::consts::ARCH,
            super::super::super::install::host_is_musl(),
        )
        .unwrap_or_else(|| "linux-x86_64".to_owned());
        let registry = json!({
            "agents": [
                {
                    "id": "safe-agent",
                    "name": "Safe Agent",
                    "description": "Official ACP runtime",
                    "vendor": "Example",
                    "version": "1.2.3",
                    "website": "https://example.com/agent",
                    "distribution": {
                        "binary": {
                            (target.clone()): {
                                "archive": "https://example.com/safe-agent.tar.gz",
                                "cmd": "./bin/safe-agent",
                                "args": ["acp"]
                            }
                        }
                    }
                },
                {
                    "id": "insecure-http",
                    "distribution": {
                        "binary": {
                            (target.clone()): {
                                "archive": "http://example.com/bad.tar.gz",
                                "cmd": "./bad"
                            }
                        }
                    }
                },
                {
                    "id": "traversal-cmd",
                    "distribution": {
                        "binary": {
                            (target): {
                                "archive": "https://example.com/bad.tar.gz",
                                "cmd": "../evil"
                            }
                        }
                    }
                },
                {
                    "id": "bad/id",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": "https://example.com/bad.tar.gz",
                                "cmd": "./bad"
                            }
                        }
                    }
                }
            ]
        });

        let parsed = parse_acp_registry_descriptors(&registry);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "safe-agent");
        assert_eq!(parsed[0].kind, ExternalAgentKind::Registry);
        assert_eq!(parsed[0].binary_names, vec!["safe-agent"]);
        assert_eq!(parsed[0].default_args, vec!["acp"]);
        assert_eq!(
            parsed[0].docs_url.as_deref(),
            Some("https://example.com/agent")
        );
    }

    #[tokio::test]
    async fn discover_external_agents_delegates_antigravity_and_is_honest_for_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mgr = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
        let statuses = discover_external_agents(Some(&mgr), Some(dir.path())).await;
        assert_eq!(statuses.len(), 7);
        let agy = statuses
            .iter()
            .find(|s| s.descriptor.id == ANTIGRAVITY_ACP_PROVIDER_ID)
            .expect("agy status");
        assert!(agy.can_manage_profiles);
        assert!(agy.can_refresh_usage);

        let missing = probe_external_agent(
            ExternalAgentDescriptor {
                id: "missing-cli-test".to_owned(),
                provider_id: "missing-cli-test".to_owned(),
                display_name: "Missing".to_owned(),
                vendor: "None".to_owned(),
                kind: ExternalAgentKind::Custom,
                protocol: ExternalAgentProtocol::AcpV1,
                description: "Test".to_owned(),
                binary_names: vec!["escape_nonexistent_agent_binary_xyz".to_owned()],
                default_args: Vec::new(),
                registry_id: None,
                min_version: None,
                recommended_version: None,
                install_hint: Some("Install it".to_owned()),
                login_command: None,
                docs_url: None,
                tos_safe: true,
                control_plane_route: "/api/agents/missing-cli-test".to_owned(),
                subscription_plans: Vec::new(),
                auth_methods: Vec::new(),
            },
            None,
            None,
        )
        .await;
        assert_eq!(
            missing.availability,
            ExternalAgentAvailability::NotInstalled
        );
        assert!(!missing.installed);
        assert!(!missing.signed_in);
        assert_eq!(missing.message.as_deref(), Some("Install it"));
    }
}
