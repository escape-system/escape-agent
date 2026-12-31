//! Isolated Antigravity ACP profile setup, `~/.gemini` config linking, OAuth URL /
//! loopback validation, headless `--login` flow, and profile MCP settle detection.
//!
//! Mirrors T3 Code's hardened isolation boundary:
//! - Private `--gemini-dir` & `--app-data-dir antigravity-acp` with `0o700` dirs
//! - `AGY_ACP_FORCE_FILE_STORAGE=1` + `SSH_CONNECTION` loopback so `agy` stores
//!   credentials per profile instead of sharing a single OS keyring slot
//! - Secret-free `settings.json` (API keys only enter runtime child env when needed)
//! - Strict Google OAuth & loopback callback validation + symlink-proof path checks

mod auth;
mod mcp_links;
mod oauth;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::discovery::{RuntimeVersion, managed_child_env, resolve_ca_bundle};
use super::error::Result;
use mcp_links::link_user_gemini_config;

/// Custom agent name generated inside the isolated profile and selected with `--agent`.
pub const CUSTOM_AGENT_NAME: &str = "escape-agent-harness";
/// Minimum `agy` version supporting markdown custom agents with `excludeDefaultComponents`
/// and the `--agent` selection flag.
pub const CUSTOM_AGENT_MIN_VERSION: RuntimeVersion = RuntimeVersion::new(1, 2, 1);
const CUSTOM_AGENT_HASH_FILE: &str = "escape-agent-harness.hash";

pub use auth::{
    AntigravityAuthConfig, AntigravityAuthMethod, ManagedPath, antigravity_managed_path,
};
pub(in crate::acp) use auth::{has_safe_acp_session_storage, is_valid_acp_session_id};
pub use mcp_links::{
    filter_duplicate_mcp_servers, parse_language_server_port, read_profile_mcp_names,
    wait_for_profile_mcp_servers,
};
pub use oauth::{
    CodeLoginProcess, LoginRedirectKind, PendingOAuthAuthorization, forward_loopback_callback,
    friendly_auth_error, is_sign_in_required_rpc, parse_authorization_url, validate_callback_url,
    validate_login_code_response,
};

/// Parent-process environment variables forwarded into `agy usage --json`.
///
/// Covers POSIX shell/temp variables plus the Windows system variables required
/// by the runtime's bundled Electron/Node process (`WINDIR`, `HOMEDRIVE`,
/// `HOMEPATH`, `PROGRAMDATA`, `PROGRAMFILES`, `PROGRAMFILES(X86)`, `USERNAME`,
/// `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`, `OS`).
const USAGE_ENV_PASSTHROUGH_KEYS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "HOMEDRIVE",
    "HOMEPATH",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "USERNAME",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "LOCALAPPDATA",
    "APPDATA",
    "TMPDIR",
    "TEMP",
    "TMP",
    "XDG_RUNTIME_DIR",
];

fn collect_passthrough_env<F>(keys: &[&str], mut lookup: F) -> Vec<(String, String)>
where
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    let mut vars = Vec::new();
    for key in keys {
        if let Some(val) = lookup(key).filter(|value| !value.is_empty()) {
            vars.push(((*key).to_owned(), val.to_string_lossy().into_owned()));
        }
    }
    vars
}

/// Isolated Antigravity ACP profile on disk.
#[derive(Debug, Clone)]
pub struct AntigravityProfile {
    pub gemini_home: PathBuf,
    pub acp_dir: PathBuf,
    pub token_path: PathBuf,
    pub usage_home: PathBuf,
    pub ca_bundle_path: Option<PathBuf>,
}

impl AntigravityProfile {
    /// Derives isolated profile paths for `profile_id` under `state_dir`.
    #[must_use]
    pub fn for_instance(state_dir: &Path, profile_id: &str) -> Self {
        let digest = Sha256::digest(profile_id.as_bytes());
        let key = escape_types::hex::encode(digest);
        let gemini_home = state_dir.join("providers").join("antigravity").join(&key);
        let acp_dir = gemini_home.join("antigravity-acp");
        let token_path = acp_dir.join("antigravity-oauth-token");
        let usage_home = gemini_home.join("usage-home");
        let ca_bundle_path = resolve_ca_bundle(std::env::var("NIX_SSL_CERT_FILE").ok().as_deref());
        Self {
            gemini_home,
            acp_dir,
            token_path,
            usage_home,
            ca_bundle_path,
        }
    }

    /// Prepares directories, secret-free `settings.json`, and links `~/.gemini` rules/skills/MCPs.
    pub fn prepare(&self, auth: &AntigravityAuthConfig, user_home: Option<&Path>) -> Result<()> {
        for dir in [&self.gemini_home, &self.acp_dir] {
            std::fs::create_dir_all(dir)?;
            set_private_dir_perms(dir)?;
        }
        let settings_path = self.acp_dir.join("settings.json");
        crate::storage::write_private_atomic(&settings_path, auth.settings_json().as_bytes())?;
        self.write_custom_agent()?;

        let home = user_home.map(PathBuf::from).or_else(default_user_home);
        if let Some(home) = home {
            link_user_gemini_config(&self.gemini_home, &home);
        }
        Ok(())
    }

    /// Path of the generated custom agent markdown inside this isolated profile.
    ///
    /// Discovery was verified against `agy` 1.6.4: global custom agents live under
    /// `<gemini-dir>/config/agents/<name>.md` (or `<name>/agent.md`).
    #[must_use]
    pub fn custom_agent_path(&self) -> PathBuf {
        self.gemini_home
            .join("config")
            .join("agents")
            .join(format!("{CUSTOM_AGENT_NAME}.md"))
    }

    /// Deterministic custom agent markdown (frontmatter + H1-delimited system prompt).
    ///
    /// `excludeDefaultComponents: true` opts out of `agy` default prompt sections and
    /// built-in tools; `inheritMcp: true` keeps `session/new` MCP servers (including
    /// the `escape-agent` bridge) attached. The full harness prompt is still appended
    /// dynamically per session through `_meta.antigravity.systemPrompt.append`.
    #[must_use]
    pub fn custom_agent_markdown(&self) -> String {
        "---\n\
         description: Escape Agent ACP harness agent\n\
         mainAgent: true\n\
         subagent: false\n\
         excludeDefaultComponents: true\n\
         inheritMcp: true\n\
         ---\n\
         \n\
         # Escape Agent Harness\n\
         \n\
         You are running inside the Escape Agent ACP control plane. Follow the \
         Escape Agent runtime policy and system prompt appended to this session; \
         use the Escape Agent MCP bridge tools for actions instead of built-in \
         `agy` tools.\n"
            .to_owned()
    }

    /// SHA-256 hex digest of [`Self::custom_agent_markdown`].
    #[must_use]
    pub fn custom_agent_hash(&self) -> String {
        let digest = Sha256::digest(self.custom_agent_markdown().as_bytes());
        escape_types::hex::encode(digest)
    }

    /// Hash of the generated agent signature (`name:hash`) for policy/session keys.
    #[must_use]
    pub fn custom_agent_signature(&self) -> String {
        format!("{CUSTOM_AGENT_NAME}:{}", self.custom_agent_hash())
    }

    /// Hash of the custom agent file currently on disk, if readable.
    #[must_use]
    pub fn custom_agent_file_hash(&self) -> Option<String> {
        let bytes = std::fs::read(self.custom_agent_path()).ok()?;
        let digest = Sha256::digest(&bytes);
        Some(escape_types::hex::encode(digest))
    }

    /// Hash recorded by the previous profile preparation, if any.
    #[must_use]
    pub fn recorded_custom_agent_hash(&self) -> Option<String> {
        std::fs::read_to_string(self.acp_dir.join(CUSTOM_AGENT_HASH_FILE))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    }

    /// Writes the generated custom agent file and hash marker when they changed.
    pub fn write_custom_agent(&self) -> Result<()> {
        let path = self.custom_agent_path();
        let content = self.custom_agent_markdown();
        if std::fs::read(&path).ok().as_deref() != Some(content.as_bytes()) {
            let agents_dir = path
                .parent()
                .ok_or_else(|| std::io::Error::other("invalid custom agent path"))?;
            std::fs::create_dir_all(agents_dir)?;
            set_private_dir_perms(agents_dir)?;
            if let Some(config_dir) = agents_dir.parent() {
                set_private_dir_perms(config_dir)?;
            }
            crate::storage::write_private_atomic(&path, content.as_bytes())?;
        }
        let hash = self.custom_agent_hash();
        let marker_path = self.acp_dir.join(CUSTOM_AGENT_HASH_FILE);
        if std::fs::read_to_string(&marker_path).ok().as_deref() != Some(hash.as_str()) {
            crate::storage::write_private_atomic(&marker_path, hash.as_bytes())?;
        }
        Ok(())
    }

    /// Arguments passed to `agy` to run ACP against this isolated profile.
    ///
    /// Includes `--agent <CUSTOM_AGENT_NAME>`; use [`Self::acp_args_for_version`]
    /// when the resolved runtime version may predate custom agent support.
    #[must_use]
    pub fn acp_args(&self, log_file: Option<&Path>) -> Vec<String> {
        self.acp_args_with_agent(log_file, true)
    }

    /// Arguments gated by runtime version support for markdown custom agents.
    #[must_use]
    pub fn acp_args_for_version(
        &self,
        log_file: Option<&Path>,
        version: RuntimeVersion,
    ) -> Vec<String> {
        self.acp_args_with_agent(log_file, version.at_least(CUSTOM_AGENT_MIN_VERSION))
    }

    /// ACP arguments with optional custom `--agent` selection.
    #[must_use]
    pub fn acp_args_with_agent(
        &self,
        log_file: Option<&Path>,
        use_custom_agent: bool,
    ) -> Vec<String> {
        let mut args = vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            self.gemini_home.display().to_string(),
            "--app-data-dir".to_owned(),
            "antigravity-acp".to_owned(),
        ];
        if use_custom_agent {
            args.push("--agent".to_owned());
            args.push(CUSTOM_AGENT_NAME.to_owned());
        }
        if let Some(log) = log_file {
            args.push("--log-file".to_owned());
            args.push(log.display().to_string());
        }
        args
    }

    /// Builds `extra_env` for spawning `agy` inside this isolated profile.
    #[must_use]
    pub fn child_env(
        &self,
        auth: &AntigravityAuthConfig,
        suppress_browser: bool,
    ) -> Vec<(String, String)> {
        let mut vars = managed_child_env(std::env::var("NO_PROXY").ok().as_deref());
        vars.push((
            "GEMINI_HOME".to_owned(),
            self.gemini_home.display().to_string(),
        ));
        vars.push(("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned()));
        vars.push(("PYTHONUNBUFFERED".to_owned(), "1".to_owned()));
        vars.push(("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned()));
        if auth.auth_method == AntigravityAuthMethod::OAuthPersonal {
            let ssh = std::env::var("SSH_CONNECTION")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
            vars.push(("SSH_CONNECTION".to_owned(), ssh));
        }
        if auth.auth_method == AntigravityAuthMethod::GeminiApiKey && !auth.api_key.is_empty() {
            vars.push(("GEMINI_API_KEY".to_owned(), auth.api_key.to_string()));
        } else if auth.auth_method == AntigravityAuthMethod::AgentPlatform
            && !auth.api_key.is_empty()
        {
            vars.push(("GOOGLE_API_KEY".to_owned(), auth.api_key.to_string()));
        }
        if let Some(ca) = &self.ca_bundle_path {
            vars.push(("SSL_CERT_FILE".to_owned(), ca.display().to_string()));
        }
        if suppress_browser {
            // POSIX headless suppression uses `/bin/true` as a successful no-op browser.
            // Windows has no equivalent built-in no-op executable and `ShellExecute`-based
            // launchers ignore `BROWSER`; ambient `BROWSER` is already stripped via
            // REMOVED_ENVIRONMENT_KEYS, so no invalid Windows path is injected.
            #[cfg(unix)]
            vars.push(("BROWSER".to_owned(), "/bin/true".to_owned()));
        }
        vars
    }

    /// Environment for running `agy usage --json` against a temporary HOME copy of the token.
    #[must_use]
    pub fn usage_env(&self) -> Vec<(String, String)> {
        let mut vars = managed_child_env(std::env::var("NO_PROXY").ok().as_deref());
        let home_str = self.usage_home.display().to_string();
        vars.push(("HOME".to_owned(), home_str.clone()));
        vars.push(("USERPROFILE".to_owned(), home_str));
        vars.push(("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned()));
        let ssh = std::env::var("SSH_CONNECTION")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
        vars.push(("SSH_CONNECTION".to_owned(), ssh));
        if let Some(ca) = &self.ca_bundle_path {
            vars.push(("SSL_CERT_FILE".to_owned(), ca.display().to_string()));
        }
        vars.extend(collect_passthrough_env(USAGE_ENV_PASSTHROUGH_KEYS, |key| {
            std::env::var_os(key)
        }));
        vars
    }

    /// Copies the profile token to `usage_home/.gemini/antigravity-cli/antigravity-oauth-token`
    /// so `agy usage --json` reads the current instance sign-in without touching user `$HOME`.
    pub fn sync_usage_token(&self) -> Result<bool> {
        let usage_gemini = self.usage_home.join(".gemini");
        let usage_cli_dir = usage_gemini.join("antigravity-cli");
        let usage_token = usage_cli_dir.join("antigravity-oauth-token");
        if !self.token_path.is_file() {
            let _ = std::fs::remove_file(&usage_token);
            return Ok(false);
        }
        for dir in [&self.usage_home, &usage_gemini, &usage_cli_dir] {
            std::fs::create_dir_all(dir)?;
            set_private_dir_perms(dir)?;
        }
        let token_bytes = std::fs::read(&self.token_path)?;
        crate::storage::write_private_atomic(&usage_token, &token_bytes)?;
        Ok(true)
    }

    /// Removes the copied usage token (call on sign-out).
    pub fn clear_usage_token(&self) {
        let usage_token = self
            .usage_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        let _ = std::fs::remove_file(usage_token);
    }

    /// Appends `_meta.antigravity.systemPrompt.append` when supported by `capabilities`.
    #[must_use]
    pub fn session_meta(
        append_system_prompt: Option<&str>,
        supports_append: bool,
    ) -> Option<Value> {
        let text = append_system_prompt?.trim();
        if !supports_append || text.is_empty() {
            return None;
        }
        Some(json!({
            "antigravity": {
                "systemPrompt": { "append": text }
            }
        }))
    }
}

fn default_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE").filter(|value| !value.is_empty())?;
            let path = std::env::var_os("HOMEPATH").filter(|value| !value.is_empty())?;
            let mut home = PathBuf::from(drive);
            home.push(PathBuf::from(path));
            Some(home.into_os_string())
        })
        .map(PathBuf::from)
}

/// Restricts profile directories to the current user on Unix (`0o700`).
///
/// Windows profile directories inherit the user's `%LOCALAPPDATA%`/state-dir ACLs,
/// so this is an intentional no-op there.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn set_private_dir_perms(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
