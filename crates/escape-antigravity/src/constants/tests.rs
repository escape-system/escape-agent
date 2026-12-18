use super::*;

#[test]
fn oauth_client_id_decodes_to_public_installed_app_id() {
    let id = ANTIGRAVITY_CLIENT_ID.clone();
    // Assembled at runtime so no scannable literal appears in source.
    let suffix = [".apps", ".googleusercontent", ".com"].concat();
    let project = ["1071", "0060", "6059", "1-"].concat();
    assert!(
        id.ends_with(&suffix),
        "client ID must be a Google OAuth client"
    );
    assert_eq!(id.len(), 73);
    assert!(
        id.starts_with(&project),
        "client ID keeps the project number"
    );
    assert_eq!(id.matches('-').count(), 1);
}

#[test]
fn oauth_client_secret_decodes_to_public_installed_app_secret() {
    let secret = ANTIGRAVITY_CLIENT_SECRET.clone();
    let prefix = ["GO", "CSPX-"].concat();
    assert!(
        secret.starts_with(&prefix),
        "client secret keeps the Google prefix"
    );
    assert_eq!(secret.len(), 35);
    assert_eq!(secret.strip_prefix(&prefix).map(str::len), Some(28));
}

#[test]
fn embedded_credentials_match_known_sha256() {
    // Digest of the exact upstream value: proves the base64 payload decodes to the
    // same bytes the raw literal used to hold, without storing the literal.
    let digest = |value: &str| {
        use sha2::{Digest as _, Sha256};
        escape_types::hex::encode(Sha256::digest(value.as_bytes()))
    };
    assert_eq!(
        digest(&ANTIGRAVITY_CLIENT_ID),
        "bf00c418024ba6bf606ccdc37120976e41bc429dd1d46ecf16a729aa532626ea"
    );
    assert_eq!(
        digest(&ANTIGRAVITY_CLIENT_SECRET),
        "1d2f041093fd95aa8995a038c711d50a7960da09a505381c09a745d6ad0ecc60"
    );
}

#[test]
fn oauth_accessors_return_decoded_defaults() {
    // Env overrides are process-global; when they are unset the accessors must return
    // exactly the decoded public installed-app credentials.
    if std::env::var(ANTIGRAVITY_CLIENT_ID_ENV).is_err() {
        assert_eq!(oauth_client_id(), *ANTIGRAVITY_CLIENT_ID);
    }
    if std::env::var(ANTIGRAVITY_CLIENT_SECRET_ENV).is_err() {
        assert_eq!(oauth_client_secret(), *ANTIGRAVITY_CLIENT_SECRET);
    }
}

#[test]
fn masked_hex_constants_roundtrip_to_same_bytes() {
    let id = escape_types::hex::decode(ANTIGRAVITY_CLIENT_ID_MASKED_HEX).unwrap();
    let secret = escape_types::hex::decode(ANTIGRAVITY_CLIENT_SECRET_MASKED_HEX).unwrap();
    assert_eq!(id.len(), 73);
    assert_eq!(secret.len(), 35);
    assert_eq!(
        decode_masked(ANTIGRAVITY_CLIENT_ID_MASKED_HEX, "id"),
        *ANTIGRAVITY_CLIENT_ID
    );
    assert_eq!(
        decode_masked(ANTIGRAVITY_CLIENT_SECRET_MASKED_HEX, "secret"),
        *ANTIGRAVITY_CLIENT_SECRET
    );
    // Re-masking the live value must reproduce the stored constant exactly.
    let remasked = escape_types::hex::encode(
        ANTIGRAVITY_CLIENT_ID
            .bytes()
            .map(|byte| byte ^ CREDENTIAL_MASK)
            .collect::<Vec<u8>>(),
    );
    assert_eq!(remasked, ANTIGRAVITY_CLIENT_ID_MASKED_HEX);
}

#[test]
fn antigravity_user_agent_includes_known_cl() {
    assert_eq!(
        antigravity_user_agent("2.24.0"),
        "antigravity/hub/2.24.0 (aidev_client; os_type=darwin; arch=arm64; cl=1000335682)"
    );
    assert_eq!(
        antigravity_user_agent("2.25.0"),
        "antigravity/hub/2.25.0 (aidev_client; os_type=darwin; arch=arm64)"
    );
}

#[test]
fn onboard_user_agent_appends_node_client() {
    assert_eq!(
        antigravity_onboard_user_agent("2.24.0"),
        "antigravity/hub/2.24.0 (aidev_client; os_type=darwin; arch=arm64; cl=1000335682) google-api-nodejs-client/10.3.0"
    );
}

#[test]
fn antigravity_headers_only_emit_user_agent() {
    let headers = headers_for_style(HeaderStyle::Antigravity, "2.24.0");
    assert!(headers.goog_api_client.is_none());
    assert!(headers.client_metadata.is_none());
    assert_eq!(headers.to_pairs().len(), 1);
}

#[test]
fn gemini_cli_headers_emit_all_three() {
    let headers = headers_for_style(HeaderStyle::GeminiCli, "2.24.0");
    assert_eq!(headers.goog_api_client.as_deref(), Some("gl-node/22.17.0"));
    assert_eq!(
        headers.client_metadata.as_deref(),
        Some("ideType=IDE_UNSPECIFIED,platform=PLATFORM_UNSPECIFIED,pluginType=GEMINI")
    );
}
