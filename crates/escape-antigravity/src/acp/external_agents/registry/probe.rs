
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
        return ExternalAgentStatus::not_installed(descriptor);
    };

    let installed_version = probe_version_string(&binary_path, EXTERNAL_PROBE_TIMEOUT)
        .await
        .map(|raw| crate::acp::external_agents::lifecycle::normalize_version_banner(&raw));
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
        can_uninstall: false,
        managed_install: false,
        can_manage_profiles: false,
        can_refresh_usage: false,
        message,
        install: None,
        auth_flow: None,
        usage: None,
        profiles: Vec::new(),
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
        can_uninstall: st.install.active_version.is_some(),
        managed_install: st.install.active_version.is_some(),
        can_manage_profiles: true,
        can_refresh_usage: true,
        message,
        install: None,
        auth_flow: None,
        usage: None,
        profiles: Vec::new(),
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
                install_command: None,
                install_strategy: None,
                npm_package: None,
                companion_npm_packages: Vec::new(),
                github_release_repo: None,
                icon_id: None,
                login_binary: None,
                login_args: Vec::new(),
                device_code_args: Vec::new(),
                supports_device_code: false,
                login_command: None,
                docs_url: None,
                supports_profiles: false,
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
        assert_eq!(missing.message, None);
    }
}
