use std::sync::Arc;
use std::time::Duration;

use crate::common::TIMEOUT;

#[tokio::test]
async fn manager_reuses_runtime_handles_permissions_questions_plans_and_usage() {
    use escape_antigravity::acp::{
        AcpManagerEvent, AntigravityAcpConfig, AntigravityAcpManager, AntigravityAuthMethod,
        InstallPhase,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.user_home = Some(tmp.path().to_path_buf());
    cfg.extra_env = vec![
        ("FAKE_RICH_CAPS".to_owned(), "1".to_owned()),
        ("FAKE_EMIT_RICH".to_owned(), "1".to_owned()),
    ];

    let manager = Arc::new(AntigravityAcpManager::new(cfg));
    let initial = manager.status().await;
    assert!(initial.available);
    assert_eq!(initial.version.as_deref(), Some("1.5.22"));
    assert_eq!(initial.install.phase, InstallPhase::Idle);

    let mut events = manager.subscribe();
    let workdir = tmp.path().join("repo");
    std::fs::create_dir_all(&workdir).expect("workdir");

    let s1 = manager
        .new_session(&workdir, Some("default"), Some("Be concise."))
        .await
        .expect("session 1");
    let s2 = manager
        .new_session(&workdir, Some("yolo"), None)
        .await
        .expect("session 2");
    assert_ne!(s1.session_id, s2.session_id);

    // Trigger prompt on session 1 (requires permission + ask_question elicitation)
    let mgr_clone = Arc::clone(&manager);
    let sid = s1.session_id.clone();
    let prompt_task = tokio::spawn(async move { mgr_clone.send_prompt(&sid, "hi", &[]).await });

    let mut saw_plan = false;
    let mut saw_perm = false;
    let mut saw_question = false;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while (!saw_plan || !saw_perm || !saw_question) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
            match ev {
                AcpManagerEvent::SessionUpdate { update, .. }
                    if update.get("sessionUpdate").and_then(|v| v.as_str()) == Some("plan") =>
                {
                    assert_eq!(update["entries"][0]["content"], "Check build");
                    saw_plan = true;
                }
                AcpManagerEvent::PermissionRequested { request } => {
                    saw_perm = true;
                    manager
                        .reply_permission(&request.request_id, Some("allow-once"))
                        .await
                        .expect("reply perm");
                }
                AcpManagerEvent::QuestionRequested { request } => {
                    saw_question = true;
                    assert_eq!(request.questions[0].header, "Question 1");
                    assert!(request.questions[0].allow_custom_answer);
                    let mut ans = BTreeMap::new();
                    ans.insert("q1".to_owned(), vec!["prod".to_owned()]);
                    manager
                        .reply_question(&request.request_id, Some(ans))
                        .await
                        .expect("reply question");
                }
                _ => {}
            }
        }
    }
    assert!(saw_plan && saw_perm && saw_question);

    let outcome = prompt_task.await.expect("join").expect("prompt completed");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert!(outcome.failure.is_none());

    // Simulate signed-in token file and check explicit usage probe
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("acp dir");
    std::fs::write(&manager.profile().token_path, "{}").expect("token file");
    let usage = manager.refresh_usage().await.expect("usage probe");
    assert!(usage.available);
    assert_eq!(usage.windows.len(), 2);
    assert_eq!(usage.windows[0].window_duration_mins, Some(300));

    // Config option & mode changes
    let upd_s = manager
        .set_session_config(&s1.session_id, "model", "claude-sonnet-4-6")
        .await
        .expect("set config");
    assert_eq!(upd_s.session_id, s1.session_id);
    let _ = manager
        .start_auth(
            AntigravityAuthMethod::GeminiApiKey,
            Some("AIzaTestKey123".to_owned()),
        )
        .await
        .expect("api key auth");
    manager.logout().await.expect("logout");
    assert!(!manager.profile().token_path.exists());
    manager.shutdown().await;
}

#[tokio::test]
async fn installer_downloads_validates_official_agent_name_and_uninstalls() {
    use escape_antigravity::acp::{
        AntigravityInstaller, ArchiveFormat, InstallPhase, InstallerConfig, OFFICIAL_AGENT_NAME,
        ReleaseAsset, sha512_hex,
    };
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let fake_bytes = std::fs::read(env!("CARGO_BIN_EXE_fake_acp_agent")).expect("fake bin");
    let mut tar = Vec::new();
    let mut hdr = [0_u8; 512];
    let entry_name = b"bin/antigravity";
    hdr[..entry_name.len()].copy_from_slice(entry_name);
    hdr[100..108].copy_from_slice(b"0000755\0");
    hdr[124..136].copy_from_slice(format!("{:011o}\0", fake_bytes.len()).as_bytes());
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(&fake_bytes);
    let rem = fake_bytes.len() % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar).expect("gz");
    let archive = gz.finish().expect("finish");
    let digest = sha512_hex(&archive);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let archive_serve = archive.clone();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0_u8; 1024];
            let _ = sock.read(&mut buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                archive_serve.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(&archive_serve).await;
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(tmp.path().to_path_buf());
    cfg.min_free_bytes = 1024;
    cfg.extra_env
        .insert("FAKE_AGENT_NAME".to_owned(), OFFICIAL_AGENT_NAME.to_owned());
    cfg.extra_env
        .insert("FAKE_VERSION".to_owned(), "1.5.22".to_owned());
    let installer = AntigravityInstaller::new(cfg);

    let asset = ReleaseAsset {
        version: "1.5.22".to_owned(),
        url: format!("http://{addr}/release.tar.gz"),
        sha512: Some(digest),
        sha256: None,
        executable_name: "antigravity".to_owned(),
        format: ArchiveFormat::TarGz,
    };
    let state = installer.install_asset(&asset).await.expect("install");
    assert_eq!(state.phase, InstallPhase::Installed);
    assert_eq!(state.active_version.as_deref(), Some("1.5.22"));
    let active_exe = state.active_path.as_ref().expect("active exe path");
    assert!(active_exe.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked_dir = active_exe.parent().expect("bin dir");
        assert_eq!(
            std::fs::metadata(locked_dir)
                .expect("meta")
                .permissions()
                .mode()
                & 0o222,
            0,
            "installed release directory must be read-only after atomic rename"
        );
    }

    let removed = installer.uninstall().await.expect("uninstall");
    assert_eq!(removed.phase, InstallPhase::Idle);
    srv.abort();
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn installer_falls_back_to_acp_registry_after_manifest_asset_failure() {
    use escape_antigravity::acp::install::{cli_target, host_is_musl, registry_target};
    use escape_antigravity::acp::{
        AntigravityInstaller, InstallPhase, InstallerConfig, OFFICIAL_AGENT_NAME, sha256_hex,
    };
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let fake_bytes = std::fs::read(env!("CARGO_BIN_EXE_fake_acp_agent")).expect("fake bin");
    let mut tar = Vec::new();
    let mut hdr = [0_u8; 512];
    let entry_name = b"bin/antigravity";
    hdr[..entry_name.len()].copy_from_slice(entry_name);
    hdr[100..108].copy_from_slice(b"0000755\0");
    hdr[124..136].copy_from_slice(format!("{:011o}\0", fake_bytes.len()).as_bytes());
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(&fake_bytes);
    let rem = fake_bytes.len() % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar).expect("gz");
    let archive = gz.finish().expect("finish");
    let digest = sha256_hex(&archive);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    let manifest_target = cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl())
        .expect("manifest target");
    let registry_key =
        registry_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl())
            .expect("registry target");
    let manifest_path = format!("/manifests/{manifest_target}.json");
    let manifest = serde_json::json!({
        "version": "1.5.22",
        "url": format!("{base}/missing-manifest-asset.bin"),
        "sha512": "a".repeat(128),
        "executable_name": "antigravity",
        "format": "tar.gz"
    });
    let manifest_bytes = serde_json::to_vec(&manifest).expect("manifest json");
    let registry = serde_json::json!({
        "version": "1.0.0",
        "agents": [{
            "id": "antigravity-acp",
            "version": "1.5.22",
            "distribution": {
                "binary": {
                    (registry_key): {
                        "archive": format!("{base}/release.tar.gz"),
                        "cmd": "./antigravity",
                        "sha256": digest
                    }
                }
            }
        }]
    });
    let registry_bytes = serde_json::to_vec(&registry).expect("registry json");
    let archive_serve = archive.clone();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let manifest_bytes = manifest_bytes.clone();
            let manifest_path = manifest_path.clone();
            let registry_bytes = registry_bytes.clone();
            let archive_serve = archive_serve.clone();
            tokio::spawn(async move {
                let mut buf = [0_u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, content_type, body): (&str, &str, Vec<u8>) = if path == manifest_path {
                    ("200 OK", "application/json", manifest_bytes)
                } else if path == "/registry.json" {
                    ("200 OK", "application/json", registry_bytes)
                } else if path == "/release.tar.gz" {
                    ("200 OK", "application/octet-stream", archive_serve)
                } else {
                    ("404 Not Found", "text/plain", b"not found".to_vec())
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(tmp.path().to_path_buf());
    cfg.manifest_base_url = format!("{base}/manifests");
    cfg.registry_url = format!("{base}/registry.json");
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    cfg.extra_env
        .insert("FAKE_AGENT_NAME".to_owned(), OFFICIAL_AGENT_NAME.to_owned());
    cfg.extra_env
        .insert("FAKE_VERSION".to_owned(), "1.5.22".to_owned());
    let installer = AntigravityInstaller::new(cfg);

    let state = installer
        .install_from_manifest()
        .await
        .expect("registry fallback installs");
    assert_eq!(state.phase, InstallPhase::Installed);
    assert_eq!(state.active_version.as_deref(), Some("1.5.22"));
    assert!(state.active_path.as_ref().expect("active path").exists());
    let removed = installer.uninstall().await.expect("uninstall");
    assert_eq!(removed.phase, InstallPhase::Idle);
    srv.abort();
}

#[tokio::test]
async fn multi_profile_pool_switches_and_rotates_cleanly() {
    use escape_antigravity::acp::{
        AntigravityAcpConfig, AntigravityAcpManager, AntigravityAuthMethod,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    let manager = AntigravityAcpManager::new(cfg.clone());
    assert_eq!(manager.active_profile_id(), "default");

    let list = manager
        .add_profile(
            "work",
            Some("Work Account"),
            Some(AntigravityAuthMethod::OAuthPersonal),
        )
        .expect("add work profile");
    assert_eq!(list.len(), 2);

    // Mark both default & work as signed-in isolated OAuth profiles.
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("default acp dir");
    std::fs::write(manager.profile().token_path, "{}").expect("default token");

    let list = manager.select_profile("work").await.expect("select work");
    assert_eq!(manager.active_profile_id(), "work");
    assert!(list.iter().find(|p| p.id == "work").expect("work").active);
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("work acp dir");
    std::fs::write(manager.profile().token_path, "{}").expect("work token");

    // Manual pool rotation moves from `work` -> signed-in `default`.
    let rotated = manager
        .rotate_profile("manual_rotate")
        .await
        .expect("rotate ok");
    assert_eq!(rotated.as_deref(), Some("default"));
    assert_eq!(manager.active_profile_id(), "default");

    // Reopen manager from disk to verify persistence and secret-free registry.
    let reopened = AntigravityAcpManager::new(cfg);
    assert_eq!(reopened.active_profile_id(), "default");
    assert_eq!(reopened.list_profiles().len(), 2);
    let registry_raw =
        std::fs::read_to_string(tmp.path().join("acp-profiles.json")).expect("registry");
    assert!(!registry_raw.contains("AIza"), "no secrets persisted");

    let after_del = reopened.remove_profile("work").await.expect("remove work");
    assert_eq!(after_del.len(), 1);
}

#[tokio::test]
async fn code_login_process_with_fake_agent_preserves_home_and_cancels_cleanly() {
    use escape_antigravity::acp::discovery::{AntigravityRuntime, RuntimeSource, RuntimeVersion};
    use escape_antigravity::acp::profile::{
        AntigravityAuthConfig, AntigravityAuthMethod, AntigravityProfile, CodeLoginProcess,
        LoginRedirectKind,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let state_dir = tmp.path().join("state");
    let user_home = tmp.path().join("user_home");
    let isolated_cfg = user_home.join(".gemini/config");
    std::fs::create_dir_all(&isolated_cfg).expect("mkdir");
    std::fs::write(isolated_cfg.join("mcp_config.json"), "{}").expect("write mcp");

    let profile = AntigravityProfile::for_instance(&state_dir, "default");
    let auth = AntigravityAuthConfig {
        auth_method: AntigravityAuthMethod::OAuthPersonal,
        ..AntigravityAuthConfig::default()
    };
    let runtime = AntigravityRuntime {
        program: std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent")),
        version: RuntimeVersion::new(1, 5, 22),
        source: RuntimeSource::Configured,
    };

    let proc = CodeLoginProcess::start_with_home(
        &runtime,
        &profile,
        &auth,
        Some(&user_home),
        tmp.path(),
        Duration::from_secs(10),
    )
    .await
    .expect("start --login");
    assert_eq!(proc.authorization.kind, LoginRedirectKind::Code);
    assert_eq!(proc.authorization.state, "fake_state_123");
    #[cfg(unix)]
    assert!(profile.gemini_home.join("config/mcp_config.json").exists());

    proc.cancel().await;
}
