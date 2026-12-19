use super::*;
use std::collections::HashMap;

#[test]
fn parses_remote_and_local() {
    let value = serde_json::json!({
        "timeout": {"startup": 1000, "catalog": 1000, "execution": 2000},
        "servers": {
            "github": {
                "type": "remote",
                "url": "https://mcp.example.com/mcp",
                "headers": {"Authorization": "Bearer x"},
                "oauth": {"client_id": "abc", "scope": "repo"},
                "protocol": "auto",
                "codemode": true
            },
            "fs": {
                "type": "local",
                "command": ["npx", "-y", "server"],
                "cwd": ".",
                "environment": {"NODE_OPTIONS": "--max-old-space-size=512"},
                "timeout": {"startup": 60, "execution": 600}
            }
        }
    });
    let config = McpConfig::from_value(&value).expect("config");
    assert_eq!(config.servers.len(), 2);
    let github = config.servers.get("github").expect("github");
    assert!(matches!(github, McpServerConfig::Remote(_)));
    assert_eq!(github.protocol(), Protocol::Auto);
    assert_eq!(
        config.timeout_for("github").startup(),
        Duration::from_millis(1000)
    );
    assert_eq!(
        config.timeout_for("github").execution(),
        Duration::from_millis(2000)
    );
    let fs = config.servers.get("fs").expect("fs");
    assert_eq!(fs.timeout().startup(), Duration::from_millis(60));
    assert_eq!(
        config.timeout_for("fs").catalog(),
        Duration::from_millis(1000)
    );
    assert_eq!(
        config.timeout_for("fs").execution(),
        Duration::from_millis(600)
    );
    assert!(fs.codemode());
}

#[test]
fn oauth_false_disables() {
    let value = serde_json::json!({
        "servers": {"x": {"type": "remote", "url": "https://example.com/mcp", "oauth": false}}
    });
    let config = McpConfig::from_value(&value).expect("config");
    let server = config.servers.get("x").expect("x");
    match server {
        McpServerConfig::Remote(remote) => {
            assert!(matches!(remote.oauth, Some(OAuthSetting::Disabled(false))));
            assert!(
                remote
                    .oauth
                    .as_ref()
                    .and_then(OAuthSetting::enabled)
                    .is_none()
            );
        }
        McpServerConfig::Local(_) => panic!("expected remote"),
    }
}

#[test]
fn rejects_bad_entries() {
    let cases = [
        serde_json::json!({"servers": {"a": {"type": "remote", "url": "ftp://x"}}}),
        serde_json::json!({"servers": {"a": {"type": "local", "command": []}}}),
        serde_json::json!({"servers": {"a": {"type": "weird"}}}),
        serde_json::json!({"servers": {"a": {"type": "remote", "url": "https://x", "oauth": true}}}),
        serde_json::json!({"timeout": {"startup": 0}}),
    ];
    for case in cases {
        assert!(McpConfig::from_value(&case).is_err(), "accepted {case}");
    }
}

#[test]
fn disabled_bool_is_honored() {
    let value = serde_json::json!({
        "servers": {"off": {"type": "local", "command": ["x"], "disabled": true}}
    });
    let config = McpConfig::from_value(&value).expect("config");
    assert!(config.servers.get("off").expect("off").disabled());
}

#[test]
fn expands_env_and_leaves_unknown_tokens() {
    let mut environment = HashMap::new();
    environment.insert("TOKEN".to_owned(), "secret".to_owned());
    let map = BTreeMap::from([
        ("Authorization".to_owned(), "Bearer {env:TOKEN}".to_owned()),
        ("X-Literal".to_owned(), "{not-a-token}".to_owned()),
    ]);
    let expanded = expand_placeholders(&map, &environment).expect("expand");
    assert_eq!(expanded["Authorization"], "Bearer secret");
    assert_eq!(expanded["X-Literal"], "{not-a-token}");
    assert!(
        expand_placeholders(
            &BTreeMap::from([("A".to_owned(), "{env:MISSING}".to_owned())]),
            &environment
        )
        .is_err()
    );
}

#[test]
fn env_placeholder_lookup_supports_windows_casing() {
    let environment = HashMap::from([("Path".to_owned(), "C:\\bin".to_owned())]);
    assert_eq!(
        super::parse::environment_value(&environment, "Path", false),
        Some("C:\\bin")
    );
    assert_eq!(
        super::parse::environment_value(&environment, "PATH", false),
        None
    );
    assert_eq!(
        super::parse::environment_value(&environment, "PATH", true),
        Some("C:\\bin")
    );

    // Exact matches win even when case-insensitive lookup is enabled.
    let both = HashMap::from([
        ("Path".to_owned(), "mixed".to_owned()),
        ("PATH".to_owned(), "upper".to_owned()),
    ]);
    assert_eq!(
        super::parse::environment_value(&both, "PATH", true),
        Some("upper")
    );
}
