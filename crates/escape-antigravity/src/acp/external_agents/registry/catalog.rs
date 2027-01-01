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
            install_command: Some("curl -fsSL https://antigravity.google/cli/install.sh | bash".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::ManagedBinary),
            npm_package: None,
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: Some("google".to_owned()),
            login_binary: Some("agy".to_owned()),
            login_args: vec!["acp".to_owned(), "--login".to_owned()],
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("agy acp --login".to_owned()),
            docs_url: Some("https://agentclientprotocol.com/".to_owned()),
            supports_profiles: true,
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
            binary_names: vec!["claude-agent-acp".to_owned()],
            default_args: Vec::new(),
            registry_id: Some("claude-agent-acp".to_owned()),
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install `@agentclientprotocol/claude-agent-acp` from npm or the ACP Registry.".to_owned()),
            install_command: Some("npm install -g @agentclientprotocol/claude-agent-acp".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::NpmPackage),
            npm_package: Some("@agentclientprotocol/claude-agent-acp".to_owned()),
            companion_npm_packages: vec!["@anthropic-ai/claude-code".to_owned()],
            github_release_repo: None,
            icon_id: Some("anthropic".to_owned()),
            login_binary: Some("claude".to_owned()),
            login_args: vec!["login".to_owned()],
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("claude login".to_owned()),
            docs_url: Some("https://docs.anthropic.com/en/docs/claude-code".to_owned()),
            supports_profiles: true,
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
            description: "Official OpenAI Codex CLI app-server (`codex app-server`) using your local Codex login.".to_owned(),
            binary_names: vec!["codex".to_owned()],
            default_args: vec!["app-server".to_owned()],
            registry_id: None,
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install the official OpenAI Codex CLI (`@openai/codex`).".to_owned()),
            install_command: Some("npm install -g @openai/codex".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::NpmPackage),
            npm_package: Some("@openai/codex".to_owned()),
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: Some("openai".to_owned()),
            login_binary: Some("codex".to_owned()),
            login_args: vec!["login".to_owned()],
            device_code_args: vec!["login".to_owned(), "--device-auth".to_owned()],
            supports_device_code: true,
            login_command: Some("codex login".to_owned()),
            docs_url: Some("https://developers.openai.com/codex".to_owned()),
            supports_profiles: true,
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
            install_command: Some("npm install -g @google/gemini-cli".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::NpmPackage),
            npm_package: Some("@google/gemini-cli".to_owned()),
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: Some("google".to_owned()),
            login_binary: Some("gemini".to_owned()),
            login_args: Vec::new(),
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("gemini".to_owned()),
            docs_url: Some("https://github.com/google-gemini/gemini-cli".to_owned()),
            supports_profiles: true,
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
            install_hint: Some("Install the official GitHub Copilot CLI (`@github/copilot`).".to_owned()),
            install_command: Some("npm install -g @github/copilot".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::NpmPackage),
            npm_package: Some("@github/copilot".to_owned()),
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: Some("github-copilot".to_owned()),
            login_binary: Some("copilot".to_owned()),
            login_args: vec!["login".to_owned()],
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("copilot login".to_owned()),
            docs_url: Some("https://github.com/features/copilot/cli".to_owned()),
            supports_profiles: true,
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
            install_command: Some("curl -fsSL https://cli.kiro.dev/install | bash".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::RegistryArchive),
            npm_package: None,
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: None,
            login_binary: Some("kiro-cli".to_owned()),
            login_args: vec!["login".to_owned()],
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("kiro-cli login".to_owned()),
            docs_url: Some("https://kiro.dev/docs/cli/".to_owned()),
            supports_profiles: true,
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
            install_command: Some("curl -fsSL https://github.com/aaif-goose/goose/releases/download/stable/download_cli.sh | bash".to_owned()),
            install_strategy: Some(escape_types::ExternalAgentInstallKind::RegistryArchive),
            npm_package: None,
            companion_npm_packages: Vec::new(),
            github_release_repo: Some("aaif-goose/goose".to_owned()),
            icon_id: None,
            login_binary: Some("goose".to_owned()),
            login_args: vec!["configure".to_owned()],
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: Some("goose configure".to_owned()),
            docs_url: Some("https://block.github.io/goose/".to_owned()),
            supports_profiles: true,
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
            install_command: None,
            install_strategy: Some(escape_types::ExternalAgentInstallKind::RegistryArchive),
            npm_package: None,
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: None,
            login_binary: None,
            login_args: Vec::new(),
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: None,
            docs_url,
            supports_profiles: true,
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
