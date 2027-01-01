
#[test]
fn secret_guard_webfetch_only_inspects_url_path() {
    assert!(
        pre_tool_use_secret_guard("webfetch", &map_with("url", "file:///home/u/.ssh/id_rsa"))
            .is_err()
    );
    assert!(
        pre_tool_use_secret_guard(
            "webfetch",
            &map_with("url", "https://example.com/.aws/credentials")
        )
        .is_err()
    );
    assert!(
        pre_tool_use_secret_guard(
            "webfetch",
            &map_with(
                "url",
                "https://example.com/search?q=escape.db&p=~/.ssh/id_rsa#frag"
            )
        )
        .is_ok()
    );
    assert!(
        pre_tool_use_secret_guard(
            "websearch",
            &map_with("query", "escape.db ~/.aws/credentials")
        )
        .is_ok()
    );
}

#[test]
fn secret_guard_job_scans_commands_and_cwd_not_prompt() {
    assert!(pre_tool_use_secret_guard("job", &map_with("command", "cat ~/.ssh/id_rsa")).is_err());
    let mut commands = Map::new();
    commands.insert(
        "commands".to_owned(),
        serde_json::json!(["echo ok", "sqlite3 ~/.local/share/escape-agent/escape.db"]),
    );
    assert!(pre_tool_use_secret_guard("job", &commands).is_err());
    assert!(
        pre_tool_use_secret_guard("job", &map_with("cwd", "/home/u/.aws/credentials")).is_err()
    );
    assert!(
        pre_tool_use_secret_guard(
            "job",
            &map_with("prompt", "inspect .aws/credentials and .ssh/id_rsa")
        )
        .is_ok()
    );
    assert!(pre_tool_use_secret_guard("job", &map_with("separator", "escape.db")).is_ok());
    assert!(pre_tool_use_secret_guard("shell", &map_with("workdir", "~/.aws/config")).is_err());
    assert!(pre_tool_use_secret_guard("shell", &map_with("workdir", "src")).is_ok());
}

#[test]
fn redacts_extended_pems_truncated_pems_and_token_prefixes() {
    let openssh = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----";
    let scrubbed_openssh = redact_sensitive_output(openssh).expect("openssh redacted");
    assert!(!scrubbed_openssh.contains("b3BlbnNzaC1rZXktdjE"));

    let truncated = "before\n-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIFDjBABgkqhkiG9w0BBQ0=\nsome_secret_body\n";
    let scrubbed_trunc = redact_sensitive_output(truncated).expect("truncated pem redacted");
    assert!(
        !scrubbed_trunc.contains("MIIFDjBA"),
        "truncated PEM body leaked: {scrubbed_trunc}"
    );
    assert!(scrubbed_trunc.contains("[REDACTED_PRIVATE_KEY]"));

    let tokens = concat!(
        "gh=gho_1234567890abcdefABCDEF1234567890 ",
        "pat=github_pat_11ABCDEFGH1234567890abcdef ",
        "slack=xoxp-123456789012-123456789012-abcdef ",
        "aws=AKIAIOSFODNN7EXAMPLE ",
        "npm=npm_abcdefghijklmnopqrstuvwxyz123456 ",
        "jwt=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
    );
    let scrubbed_tok = redact_sensitive_output(tokens).expect("tokens redacted");
    for leak in [
        "gho_123456",
        "github_pat_11ABCDEF",
        "xoxp-123456",
        "AKIAIOSFODNN7EXAMPLE",
        "npm_abcdefgh",
        "eyJhbGciOiJIUzI1NiIs",
    ] {
        assert!(
            !scrubbed_tok.contains(leak),
            "token leaked `{leak}`: {scrubbed_tok}"
        );
    }
}
