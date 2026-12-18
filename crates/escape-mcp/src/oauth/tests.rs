use super::client::well_known;
use super::*;

#[test]
fn pkce_rfc7636_vector() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        code_challenge(verifier),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn generated_verifier_is_url_safe_and_long_enough() {
    let pkce = pkce_pair();
    assert!((43..=128).contains(&pkce.verifier.len()));
    assert!(
        pkce.verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    assert_eq!(pkce.challenge, code_challenge(&pkce.verifier));
    assert_ne!(random_state(), random_state());
}

#[test]
fn authorization_url_contains_pkce_and_resource() {
    let metadata = OAuthMetadata {
        issuer: "https://auth.example.com".to_owned(),
        authorization_endpoint: "https://auth.example.com/authorize".to_owned(),
        token_endpoint: "https://auth.example.com/token".to_owned(),
        registration_endpoint: None,
        scopes_supported: None,
        code_challenge_methods_supported: Some(vec!["S256".to_owned()]),
        token_endpoint_auth_methods_supported: None,
    };
    let url = authorization_url(
        &metadata,
        &AuthorizationRequest {
            client_id: "client",
            redirect_uri: "http://127.0.0.1:1234/callback",
            state: "state",
            code_challenge: "challenge",
            scope: Some("repo read"),
            resource: Some("https://mcp.example.com/mcp"),
        },
    )
    .expect("url");
    let pairs: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs["response_type"], "code");
    assert_eq!(pairs["code_challenge_method"], "S256");
    assert_eq!(pairs["client_id"], "client");
    assert_eq!(pairs["scope"], "repo read");
    assert_eq!(pairs["resource"], "https://mcp.example.com/mcp");
}

#[test]
fn well_known_keeps_resource_path() {
    let url = Url::parse("https://example.com/api/mcp").expect("url");
    assert_eq!(
        well_known(&url, "/.well-known/oauth-protected-resource").as_str(),
        "https://example.com/.well-known/oauth-protected-resource/api/mcp"
    );
}
