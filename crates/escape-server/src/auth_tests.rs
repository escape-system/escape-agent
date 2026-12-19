use super::*;

#[test]
fn percent_decoding() {
    assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
    assert_eq!(percent_decode("a+b").as_deref(), Some("a b"));
    assert_eq!(
        percent_decode("eyJhIjoxfQ%3D%3D").as_deref(),
        Some("eyJhIjoxfQ==")
    );
    assert_eq!(percent_decode("%zz"), None);
}

#[test]
fn query_param_finds_value() {
    assert_eq!(
        query_param("a=1&auth_token=abc%3D", "auth_token").as_deref(),
        Some("abc=")
    );
    assert_eq!(query_param("a=1", "auth_token"), None);
}

#[test]
fn constant_time_compare() {
    assert!(constant_time_eq("secret", "secret"));
    assert!(!constant_time_eq("secret", "secreT"));
}

#[test]
fn allowed_hosts_reject_rebinding_names() {
    let hosts = AllowedHosts::from_bind_hostname(Some("127.0.0.1"));
    for allowed in ["localhost", "localhost:4096", "127.0.0.1", "[::1]:4096"] {
        assert!(hosts.permits(allowed), "rejected {allowed}");
    }
    for rejected in ["evil.example", "localhost.evil.example", "0.0.0.0"] {
        assert!(!hosts.permits(rejected), "accepted {rejected}");
    }
}

#[test]
fn wildcard_bind_accepts_any_host() {
    for bind in ["0.0.0.0", "::", "[::]"] {
        let hosts = AllowedHosts::from_bind_hostname(Some(bind));
        assert!(hosts.permits("lane.example:4096"), "rejected for {bind}");
        assert!(hosts.permits("127.0.0.1:4096"), "rejected for {bind}");
    }
}

#[test]
fn configured_bind_hostname_is_accepted() {
    let hosts = AllowedHosts::from_bind_hostname(Some("workhost.local"));
    assert!(hosts.permits("workhost.local:4096"));
    assert!(!hosts.permits("other.local:4096"));
}

#[test]
fn empty_password_disables_auth_at_state_construction() {
    let info = || escape_types::ServerInfo {
        version: "0.0.0-test".to_owned(),
        pid: 1,
        hostname: Some("127.0.0.1".to_owned()),
        urls: Vec::new(),
        paths: escape_types::ServerPaths {
            tmp: std::env::temp_dir().to_string_lossy().into_owned(),
        },
        capabilities: None,
    };
    let empty = crate::AppState::new(info(), Some(String::new()), std::env::temp_dir());
    assert!(
        empty.password().is_none(),
        "empty password must disable auth"
    );
    let configured = crate::AppState::new(info(), Some("secret".to_owned()), std::env::temp_dir());
    assert_eq!(configured.password(), Some("secret"));
}

#[test]
fn session_tokens_are_credentials() {
    let token = crate::session_token::issue("secret");
    let key = crate::session_token::derive_key("secret");
    assert!(token_matches_cached(&token, "secret", Some(&key), None));
    assert!(!token_matches_cached(&token, "other", None, None));
    let basic_token = format!("Basic {}", BASE64.encode(format!("escape:{token}")));
    let basic_password = format!("Basic {}", BASE64.encode("escape:secret"));
    assert!(basic_matches_cached(
        &basic_token,
        "secret",
        Some(&key),
        None
    ));
    assert!(basic_matches_cached(
        &basic_password,
        "secret",
        Some(&key),
        None
    ));
    assert!(!basic_matches_cached(&basic_token, "other", None, None));
    let wrong_user = format!("Basic {}", BASE64.encode(format!("other:{token}")));
    assert!(!basic_matches_cached(
        &wrong_user,
        "secret",
        Some(&key),
        None
    ));
}
