use super::*;
use zeroize::Zeroizing;

#[test]
fn parses_valid_loopback_and_code_urls_and_rejects_bad_origins() {
    let loopback = parse_authorization_url(
        "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&state=abc123&redirect_uri=http%3A%2F%2F127.0.0.1%3A54321%2F",
        LoginRedirectKind::Loopback,
    )
    .expect("loopback");
    assert_eq!(loopback.state, "abc123");
    assert_eq!(loopback.redirect_uri, "http://127.0.0.1:54321/");

    let cb = validate_callback_url(
        &loopback,
        "http://127.0.0.1:54321/?state=abc123&code=xyz&iss=https%3A%2F%2Faccounts.google.com",
    )
    .expect("valid callback");
    assert_eq!(cb.port(), Some(54321));
    assert!(
        validate_callback_url(&loopback, "http://127.0.0.1:54321/?state=wrong&code=xyz").is_err()
    );

    assert!(
        parse_authorization_url(
            "https://evil.example/o/oauth2/v2/auth?response_type=code&state=s&redirect_uri=http://127.0.0.1:5000/",
            LoginRedirectKind::Loopback,
        )
        .is_err()
    );

    let code = parse_authorization_url(
        "https://accounts.google.com/o/oauth2/auth?response_type=code&state=s1&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback",
        LoginRedirectKind::Code,
    )
    .expect("code");
    assert!(validate_login_code_response(&code, "4/0A-code_123").is_some());
    assert!(validate_login_code_response(&code, "bad\ncode").is_none());
}

#[test]
fn managed_path_rejects_symlinks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("antigravity-acp").join("conversations");
    std::fs::create_dir_all(&sub).expect("mkdir");
    let db = sub.join("sess_1.db");
    std::fs::write(&db, b"sqlite").expect("write");

    let checked = antigravity_managed_path(
        dir.path(),
        &["antigravity-acp", "conversations", "sess_1.db"],
        true,
    );
    assert!(checked.is_some());

    #[cfg(unix)]
    {
        let target = tempfile::NamedTempFile::new().expect("target");
        let linked = sub.join("linked.db");
        std::os::unix::fs::symlink(target.path(), &linked).expect("symlink");
        assert!(
            antigravity_managed_path(
                dir.path(),
                &["antigravity-acp", "conversations", "linked.db"],
                true,
            )
            .is_none()
        );
    }
}

#[test]
fn profile_prepare_writes_settings_without_secrets_and_reads_mcp_names() {
    let state = tempfile::tempdir().expect("state");
    let user_home = tempfile::tempdir().expect("home");
    let gemini_cfg = user_home.path().join(".gemini").join("config");
    std::fs::create_dir_all(&gemini_cfg).expect("mkdir");
    std::fs::write(
        gemini_cfg.join("mcp_config.json"),
        r#"{"mcpServers":{"docs":{"command":"echo"},"off":{"command":"echo","disabled":true}}}"#,
    )
    .expect("write");

    let profile = AntigravityProfile::for_instance(state.path(), "default");
    let mut auth = AntigravityAuthConfig {
        auth_method: AntigravityAuthMethod::GeminiApiKey,
        api_key: Zeroizing::new("secret-api-key-value".to_owned()),
        gcp_project: String::new(),
        gcp_location: String::new(),
    };
    profile
        .prepare(&auth, Some(user_home.path()))
        .expect("prepare");
    let settings =
        std::fs::read_to_string(profile.acp_dir.join("settings.json")).expect("settings");
    assert!(!settings.contains("secret-api-key-value"));
    assert!(settings.contains("gemini-api-key"));

    let names = read_profile_mcp_names(&profile.gemini_home);
    assert!(names.contains("docs"));
    assert!(!names.contains("off"));

    auth.api_key = Zeroizing::new(String::new());
    assert!(auth.config_issue().is_some());
}

#[test]
fn usage_env_passthrough_covers_windows_system_variables() {
    for key in [
        "PATH",
        "PATHEXT",
        "COMSPEC",
        "SYSTEMROOT",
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
    ] {
        assert!(
            USAGE_ENV_PASSTHROUGH_KEYS.contains(&key),
            "missing passthrough key {key}"
        );
    }

    let vars = collect_passthrough_env(USAGE_ENV_PASSTHROUGH_KEYS, |key| match key {
        "WINDIR" => Some(std::ffi::OsString::from("C:\\Windows")),
        "PATH" => Some(std::ffi::OsString::from("C:\\Windows\\System32")),
        "NUMBER_OF_PROCESSORS" => Some(std::ffi::OsString::from("8")),
        "TEMP" => Some(std::ffi::OsString::new()),
        _ => None,
    });
    assert_eq!(
        vars,
        vec![
            ("PATH".to_owned(), "C:\\Windows\\System32".to_owned()),
            ("WINDIR".to_owned(), "C:\\Windows".to_owned()),
            ("NUMBER_OF_PROCESSORS".to_owned(), "8".to_owned()),
        ]
    );
}

#[test]
fn custom_agent_file_is_generated_with_harness_frontmatter_and_h1_body() {
    let state = tempfile::tempdir().expect("state");
    let profile = AntigravityProfile::for_instance(state.path(), "agent-test");
    let auth = AntigravityAuthConfig::default();
    assert!(profile.recorded_custom_agent_hash().is_none());
    profile.prepare(&auth, None).expect("prepare");

    let path = profile.custom_agent_path();
    assert_eq!(
        path,
        profile
            .gemini_home
            .join("config")
            .join("agents")
            .join(format!("{CUSTOM_AGENT_NAME}.md"))
    );
    let content = std::fs::read_to_string(&path).expect("agent markdown");
    assert_eq!(content, profile.custom_agent_markdown());
    assert!(content.starts_with("---\n"), "{content}");
    assert!(
        content.contains("excludeDefaultComponents: true"),
        "{content}"
    );
    assert!(content.contains("inheritMcp: true"), "{content}");
    assert!(content.contains("mainAgent: true"), "{content}");
    assert!(content.contains("subagent: false"), "{content}");
    assert!(content.contains("\n# Escape Agent Harness\n"), "{content}");

    let hash = profile.custom_agent_hash();
    assert_eq!(
        profile.custom_agent_file_hash().as_deref(),
        Some(hash.as_str())
    );
    assert_eq!(
        profile.recorded_custom_agent_hash().as_deref(),
        Some(hash.as_str())
    );
    assert_eq!(
        profile.custom_agent_signature(),
        format!("{CUSTOM_AGENT_NAME}:{hash}")
    );
    // Re-preparing with unchanged content keeps the file and marker byte-identical.
    profile.prepare(&auth, None).expect("prepare again");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), content);
    assert_eq!(
        profile.recorded_custom_agent_hash().as_deref(),
        Some(hash.as_str())
    );
}

#[test]
fn acp_args_include_custom_agent_only_for_supported_runtime_versions() {
    use crate::acp::discovery::RuntimeVersion;

    let state = tempfile::tempdir().expect("state");
    let profile = AntigravityProfile::for_instance(state.path(), "args-test");
    let log = state.path().join("acp.log");
    let args = profile.acp_args(Some(&log));
    let agent_pos = args
        .iter()
        .position(|arg| arg == "--agent")
        .expect("--agent flag");
    assert_eq!(
        args.get(agent_pos + 1).map(String::as_str),
        Some(CUSTOM_AGENT_NAME)
    );
    assert!(args.iter().any(|arg| arg == "--gemini-dir"));

    let supported = profile.acp_args_for_version(Some(&log), RuntimeVersion::new(1, 2, 1));
    assert!(supported.iter().any(|arg| arg == "--agent"));

    let legacy = profile.acp_args_for_version(Some(&log), RuntimeVersion::new(1, 1, 0));
    assert!(!legacy.iter().any(|arg| arg == "--agent"));
    assert!(legacy.iter().any(|arg| arg == "--gemini-dir"));
    assert!(legacy.iter().any(|arg| arg == "--log-file"));
}

#[test]
fn child_env_suppresses_browser_without_posix_path_leak() {
    use tempfile::tempdir;
    let state = tempdir().expect("state");
    let profile = AntigravityProfile::for_instance(state.path(), "browser-test");
    let auth = AntigravityAuthConfig::default();
    let vars = profile.child_env(&auth, true);
    #[cfg(unix)]
    assert!(
        vars.iter()
            .any(|(key, value)| key == "BROWSER" && value == "/bin/true")
    );
    #[cfg(not(unix))]
    assert!(
        !vars
            .iter()
            .any(|(key, value)| key == "BROWSER" && value == "/bin/true")
    );
    assert!(
        vars.iter()
            .any(|(key, value)| key == "AGY_ACP_FORCE_FILE_STORAGE" && value == "1")
    );
    assert!(vars.iter().any(|(key, _)| key == "SSH_CONNECTION"));
}
