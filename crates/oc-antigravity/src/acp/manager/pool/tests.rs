use super::super::super::outcome::epoch_ms_to_rfc3339;
use super::super::types::AntigravityAcpConfig;
use super::*;

#[tokio::test]
async fn switch_profile_resets_auth_secrets_and_rotation_uses_reset_at_and_validation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));

    manager
        .add_profile(
            "work",
            Some("Work"),
            Some(AntigravityAuthMethod::GeminiApiKey),
        )
        .expect("create secondary profile");

    manager
        .configure_auth(
            AntigravityAuthConfig {
                auth_method: AntigravityAuthMethod::OAuthBusiness,
                gcp_project: "proj-1".to_owned(),
                gcp_location: "us-central1".to_owned(),
                ..AntigravityAuthConfig::default()
            }
            .with_api_key("secret-key-default"),
        )
        .await
        .expect("configure auth");

    // Prepare valid token on secondary profile so rotation can target it.
    let work_profile = AntigravityProfile::for_instance(dir.path(), "work");
    std::fs::create_dir_all(&work_profile.acp_dir).expect("work dir");
    std::fs::write(&work_profile.token_path, "{}").expect("work token");
    manager
        .add_profile("work", None, Some(AntigravityAuthMethod::OAuthPersonal))
        .expect("set work oauth");

    // Trigger ValidationRequired cooldown with explicit reset_at 5 minutes in the future.
    let reset_at = epoch_ms_to_rfc3339(now_epoch_ms() + 5 * 60 * 1_000).expect("rfc3339");
    let rotated = manager
        .handle_turn_failure_rotation(TurnFailureKind::ValidationRequired, Some(&reset_at))
        .await;
    assert_eq!(rotated.as_deref(), Some("work"));

    // Verify previous auth secrets & GCP project/location did not bleed onto switched profile.
    let auth = manager.auth_config.read().await;
    assert_eq!(auth.auth_method, AntigravityAuthMethod::OAuthPersonal);
    assert!(auth.api_key.is_empty());
    assert!(auth.gcp_project.is_empty());
    assert!(auth.gcp_location.is_empty());
    drop(auth);

    // Verify cooldown on `default` recorded reason & failure count & future cooldown window.
    let snaps = manager.list_profiles();
    let default_snap = snaps.iter().find(|p| p.id == "default").expect("default");
    assert_eq!(
        default_snap.cooldown_reason.as_deref(),
        Some("validation_required")
    );
    assert_eq!(default_snap.failures, 1);
    assert!(default_snap.cooldown_until_ms.is_some());

    // Verify `session_meta` emits upstream `_meta.antigravity.systemPrompt.append` shape.
    let meta = AntigravityProfile::session_meta(Some("Be concise"), true).expect("meta");
    assert_eq!(meta["antigravity"]["systemPrompt"]["append"], "Be concise");
    assert!(meta.get("systemPromptAppend").is_none());
}
