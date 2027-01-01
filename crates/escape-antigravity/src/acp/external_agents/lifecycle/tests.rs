//! Offline unit tests for managed external-agent lifecycle (profiles, parser,
//! fake-npm isolated install, uninstall, and official CLI login runner).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use escape_types::{
    CLAUDE_ACP_PROVIDER_ID, ExternalAgentAuthFlowStatus, ExternalAgentDescriptor,
    ExternalAgentInstallKind, ExternalAgentInstallPhase, ExternalAgentKind, ExternalAgentProtocol,
};
use serde_json::json;

use super::parser::{
    extract_device_code, extract_https_url, is_valid_github_repo, is_valid_npm_package_name,
    sanitize_cli_line,
};
use super::profiles::validate_safe_id;
use super::registry_install::{parse_github_release_for_test, parse_verified_archive_for_test};
use super::{ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager};

fn sample_npm_descriptor() -> ExternalAgentDescriptor {
    ExternalAgentDescriptor {
        id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
        provider_id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
        display_name: "Claude Code (ACP)".to_owned(),
        vendor: "Anthropic".to_owned(),
        kind: ExternalAgentKind::ClaudeCode,
        protocol: ExternalAgentProtocol::AcpV1,
        description: "Test descriptor".to_owned(),
        binary_names: vec!["claude-agent-acp".to_owned()],
        default_args: Vec::new(),
        registry_id: None,
        min_version: None,
        recommended_version: None,
        install_hint: None,
        install_command: Some("npm install -g @agentclientprotocol/claude-agent-acp".to_owned()),
        install_strategy: Some(ExternalAgentInstallKind::NpmPackage),
        npm_package: Some("@agentclientprotocol/claude-agent-acp".to_owned()),
        companion_npm_packages: vec!["@anthropic-ai/claude-code".to_owned()],
        github_release_repo: None,
        icon_id: Some("anthropic".to_owned()),
        login_binary: Some("claude".to_owned()),
        login_args: vec!["login".to_owned()],
        device_code_args: Vec::new(),
        supports_device_code: false,
        login_command: Some("claude login".to_owned()),
        docs_url: None,
        supports_profiles: true,
        tos_safe: true,
        control_plane_route: "/api/agents/claude-acp".to_owned(),
        subscription_plans: Vec::new(),
        auth_methods: Vec::new(),
    }
}

#[test]
fn url_device_code_and_ansi_sanitizers_work_honestly() {
    let url_line =
        "\x1b[32mOpen https://auth.example.com/oauth/start?state=abc to continue.\x1b[0m";
    assert_eq!(
        extract_https_url(url_line).as_deref(),
        Some("https://auth.example.com/oauth/start?state=abc")
    );
    assert_eq!(extract_https_url("http://insecure.example.com/login"), None);
    assert_eq!(
        extract_device_code("Enter one-time code: ABCD-1234").as_deref(),
        Some("ABCD-1234")
    );
    assert_eq!(
        extract_device_code("Use code WXYZ-QWER in browser").as_deref(),
        Some("WXYZ-QWER")
    );
    assert_eq!(extract_device_code("Plain status line without token"), None);
    assert_eq!(extract_device_code("Date stamp 2027-0101 ignored"), None);
    assert_eq!(extract_device_code("Error HTTP-1000 occurred"), None);
    assert_eq!(extract_device_code("Listen PORT-8080 ready"), None);
    assert!(is_valid_npm_package_name(
        "@agentclientprotocol/claude-agent-acp"
    ));
    assert!(!is_valid_npm_package_name("--registry=https://evil"));
    assert!(!is_valid_npm_package_name("pkg; rm -rf /"));
    assert!(is_valid_github_repo("aaif-goose/goose"));
    assert!(!is_valid_github_repo("../evil"));
    assert!(!is_valid_github_repo("a/b/c"));
    assert_eq!(
        sanitize_cli_line("\x1b[1mHello world\x1b[0m\n"),
        "Hello world"
    );
    assert!(validate_safe_id("../evil", "profile").is_err());
    assert!(validate_safe_id("work-1", "profile").is_ok());
}

#[test]
fn registry_parser_requires_https_and_sha256_digest() {
    let good_sha = "a".repeat(64);
    let registry = json!({
        "agents": [
            {
                "id": "goose",
                "version": "1.2.3",
                "distribution": {
                    "binary": {
                        "linux-x86_64": {
                            "archive": "https://example.com/goose.tar.gz",
                            "cmd": "./goose",
                            "sha256": good_sha
                        }
                    }
                }
            },
            {
                "id": "no-digest",
                "version": "1.0.0",
                "distribution": {
                    "binary": {
                        "linux-x86_64": {
                            "archive": "https://example.com/bad.tar.gz",
                            "cmd": "./bad"
                        }
                    }
                }
            },
            {
                "id": "insecure",
                "version": "1.0.0",
                "distribution": {
                    "binary": {
                        "linux-x86_64": {
                            "archive": "http://example.com/bad.tar.gz",
                            "cmd": "./bad",
                            "sha256": good_sha
                        }
                    }
                }
            }
        ]
    });
    assert!(parse_verified_archive_for_test(&registry, "goose", "linux-x86_64").is_some());
    assert!(parse_verified_archive_for_test(&registry, "no-digest", "linux-x86_64").is_none());
    assert!(parse_verified_archive_for_test(&registry, "insecure", "linux-x86_64").is_none());

    let gh_release = json!({
        "tag_name": "v1.64.0",
        "assets": [
            {
                "name": "goose-x86_64-unknown-linux-gnu-vulkan.tar.gz",
                "browser_download_url": "https://github.com/aaif-goose/goose/releases/download/v1.64.0/goose-vulkan.tar.gz",
                "digest": format!("sha256:{good_sha}")
            },
            {
                "name": "goose-x86_64-unknown-linux-gnu.tar.gz",
                "browser_download_url": "https://github.com/aaif-goose/goose/releases/download/v1.64.0/goose.tar.gz",
                "digest": format!("sha256:{good_sha}")
            },
            {
                "name": "goose-x86_64-pc-windows-msvc.zip",
                "browser_download_url": "https://github.com/aaif-goose/goose/releases/download/v1.64.0/goose.zip",
                "digest": format!("sha256:{good_sha}")
            }
        ]
    });
    let linux = parse_github_release_for_test(&gh_release, "goose", "linux", "x86_64")
        .expect("linux goose");
    assert_eq!(linux.0, "1.64.0");
    assert!(linux.1.ends_with("/goose.tar.gz"));
    let win = parse_github_release_for_test(&gh_release, "goose", "windows", "x86_64")
        .expect("win goose");
    assert!(win.1.ends_with("/goose.zip"));
}

#[test]
fn profile_crud_is_isolated_and_persists() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = ExternalAgentLifecycleManager::new(dir.path().to_path_buf());
    let desc = sample_npm_descriptor();

    let gen0 = mgr.runtime_generation(&desc.id);
    let work = mgr.add_profile(&desc, "Work Account").expect("add work");
    assert!(mgr.runtime_generation(&desc.id) > gen0);
    assert!(work.active);
    let personal = mgr.add_profile(&desc, "Personal").expect("add personal");
    assert!(personal.active);
    let list = mgr.list_profiles(&desc.id);
    assert_eq!(list.len(), 2);
    assert_eq!(
        mgr.active_profile_id(&desc.id).as_deref(),
        Some(personal.id.as_str())
    );

    let env = mgr.active_isolated_env(&desc.id);
    let home = env
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.clone())
        .expect("HOME env");
    assert!(PathBuf::from(&home).starts_with(dir.path()));

    mgr.select_profile(&desc, &work.id).expect("select work");
    assert_eq!(
        mgr.active_profile_id(&desc.id).as_deref(),
        Some(work.id.as_str())
    );
    mgr.remove_profile(&desc, &work.id).expect("remove work");
    assert_eq!(mgr.list_profiles(&desc.id).len(), 1);
    assert_eq!(
        mgr.active_profile_id(&desc.id).as_deref(),
        Some(personal.id.as_str())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn fake_npm_install_uninstall_and_login_flow_work_end_to_end() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("root");
    let bin_dir = tempfile::tempdir().expect("bin");
    let fake_npm = bin_dir.path().join("npm");
    let script = r#"#!/bin/sh
set -eu
PREFIX=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--prefix" ]; then
    PREFIX="$2"
    shift 2
  else
    shift
  fi
done
echo "Installing package into $PREFIX"
mkdir -p "$PREFIX/node_modules/.bin"
cat > "$PREFIX/node_modules/.bin/claude-agent-acp" <<'EOF'
#!/bin/sh
echo "claude-agent-acp 1.4.2"
EOF
cat > "$PREFIX/node_modules/.bin/claude" <<'EOF'
#!/bin/sh
echo "Open https://claude.ai/oauth/device?flow=test"
echo "Verification code: ABCD-9876"
printf "Press Enter to finish: "
read -r REPLY
touch "$HOME/.logged-in"
exit 0
EOF
chmod +x "$PREFIX/node_modules/.bin/claude-agent-acp" "$PREFIX/node_modules/.bin/claude"
echo "added 1 package"
"#;
    std::fs::write(&fake_npm, script).expect("write fake npm");
    let mut perms = std::fs::metadata(&fake_npm).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_npm, perms).expect("chmod");

    let mgr = Arc::new(
        ExternalAgentLifecycleManager::new(root.path().to_path_buf())
            .with_npm_binary(Some(fake_npm))
            .with_min_free_bytes(0),
    );
    let mut rx = mgr.subscribe();
    let desc = sample_npm_descriptor();

    let started = mgr.start_install(desc.clone()).expect("start install");
    assert!(started.supported);
    let installed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(ExternalAgentLifecycleEvent::InstallUpdated { install, .. }) = rx.recv().await
                && matches!(
                    install.phase,
                    ExternalAgentInstallPhase::Installed | ExternalAgentInstallPhase::Failed
                )
            {
                return install;
            }
        }
    })
    .await
    .expect("install completion");
    assert_eq!(installed.phase, ExternalAgentInstallPhase::Installed);
    assert_eq!(installed.active_version.as_deref(), Some("1.4.2"));
    assert!(mgr.has_managed_install(&desc.id));
    assert!(
        mgr.resolve_managed_binary(&desc.id, &desc.binary_names)
            .is_some()
    );

    let auth_started = mgr
        .start_auth(desc.clone(), None, false)
        .expect("start auth");
    assert_eq!(auth_started.status, ExternalAgentAuthFlowStatus::Pending);
    assert!(auth_started.interactive);
    let mut saw_url = false;
    let mut saw_code = false;
    let mut sent_input = false;
    let auth_final = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(ExternalAgentLifecycleEvent::AuthUpdated { auth_flow, .. }) = rx.recv().await
            {
                if auth_flow.auth_url.as_deref() == Some("https://claude.ai/oauth/device?flow=test")
                {
                    saw_url = true;
                }
                if auth_flow.user_code.as_deref() == Some("ABCD-9876") {
                    saw_code = true;
                }
                if !sent_input && saw_url && saw_code {
                    mgr.send_auth_input(&desc, "ok\r").expect("send PTY input");
                    sent_input = true;
                }
                if matches!(
                    auth_flow.status,
                    ExternalAgentAuthFlowStatus::Succeeded | ExternalAgentAuthFlowStatus::Failed
                ) {
                    return auth_flow;
                }
            }
        }
    })
    .await
    .expect("auth completion");
    assert!(sent_input);
    assert_eq!(auth_final.status, ExternalAgentAuthFlowStatus::Succeeded);
    assert!(saw_url);
    assert!(saw_code);
    assert!(mgr.is_active_profile_signed_in(&desc.id));

    mgr.logout(&desc, None).expect("logout");
    assert!(!mgr.is_active_profile_signed_in(&desc.id));

    let removed = mgr.uninstall(&desc).await.expect("uninstall");
    assert_eq!(removed.phase, ExternalAgentInstallPhase::Idle);
    assert!(!mgr.has_managed_install(&desc.id));
}
