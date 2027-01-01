
#[tokio::test]
async fn failed_start_auth_does_not_corrupt_persisted_profile_auth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
    // Point to a non-existent binary so `resolve_runtime` or spawn fails cleanly.
    cfg.configured_binary = Some(dir.path().join("nonexistent-agy-bin"));
    let manager = AntigravityAcpManager::new(cfg);

    let err = manager
        .start_auth(AntigravityAuthMethod::OAuthBusiness, None)
        .await;
    assert!(err.is_err());

    let auth = manager.auth_config.read().await;
    assert_eq!(auth.auth_method, AntigravityAuthMethod::OAuthPersonal);
    drop(auth);
    let def = manager
        .list_profiles()
        .into_iter()
        .find(|p| p.id == "default")
        .expect("default profile");
    assert_eq!(def.auth_method, AntigravityAuthMethod::OAuthPersonal);

    // Also verify spawn failure (valid `--version`, fails `--login`) leaves persisted auth untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.path().join("failing-login-agy");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'agy 1.5.22'; exit 0; fi\nexit 1\n",
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut cfg2 = AntigravityAcpConfig::new(dir.path().join("state2"));
        cfg2.configured_binary = Some(script);
        let mgr2 = AntigravityAcpManager::new(cfg2);
        let err2 = mgr2
            .start_auth(AntigravityAuthMethod::OAuthBusiness, None)
            .await;
        assert!(err2.is_err());
        assert_eq!(
            mgr2.auth_config.read().await.auth_method,
            AntigravityAuthMethod::OAuthPersonal
        );
        let def2 = mgr2
            .list_profiles()
            .into_iter()
            .find(|p| p.id == "default")
            .expect("default2");
        assert_eq!(def2.auth_method, AntigravityAuthMethod::OAuthPersonal);
    }
}
