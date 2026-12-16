use std::path::Path;

use serde_json::{Map, Value};

use super::*;

#[tokio::test]
async fn bwrap_sandbox_allows_workdir_writes_and_blocks_outside_writes_when_available() {
    if !bwrap_available() {
        return;
    }
    let sandbox_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let inside_file = sandbox_dir.path().join("inside.txt");
    let outside_file = outside_dir.path().join("outside.txt");

    let script = format!(
        "echo ok > '{}' && ! touch '{}'",
        inside_file.display(),
        outside_file.display()
    );
    let (mut cmd, wrapped) = build_sandboxed_shell_command(
        Path::new("/bin/sh"),
        &["-c"],
        &script,
        sandbox_dir.path(),
        ShellSandboxMode::BubblewrapNoNet,
        &[],
        true,
    )
    .expect("bwrap setup");
    assert!(wrapped);
    let status = cmd.status().await.expect("run sandboxed");
    assert!(
        status.success(),
        "sandboxed write inside workdir should succeed and outside write must be blocked"
    );
    assert!(inside_file.exists());
    assert!(!outside_file.exists());
}

#[tokio::test]
async fn secret_env_vars_are_scrubbed_from_sandboxed_shell() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cmd, _) = build_sandboxed_shell_command(
        Path::new("/bin/sh"),
        &["-c"],
        "test -z \"$GEMINI_API_KEY\" && test -z \"$ANTHROPIC_API_KEY\"",
        dir.path(),
        ShellSandboxMode::Off,
        &[],
        true,
    )
    .expect("setup");
    let status = cmd.status().await.unwrap();
    assert!(status.success());
}

#[test]
fn redacts_api_keys_and_pem_blocks_without_touching_clean_text() {
    assert!(redact_sensitive_output("cargo test passed cleanly").is_none());
    let leaked = "GEMINI_API_KEY=AIzaSyDummyKeyValue1234567890ABCDEF and oauth=ya29.a0ARrdaM1234567890abcdef";
    let scrubbed = redact_sensitive_output(leaked).expect("redacted");
    assert!(!scrubbed.contains("AIzaSy"));
    assert!(!scrubbed.contains("ya29."));
    assert!(scrubbed.contains("[REDACTED_SECRET]"));
}

#[test]
fn pre_tool_use_secret_guard_blocks_protected_artifacts() {
    let mut input = Map::new();
    input.insert(
        "path".to_owned(),
        Value::String("/home/user/.config/opencode/antigravity-accounts.json".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("read", &input).is_err());

    for (tool, field, val) in [
        (
            "read",
            "path",
            "/state/providers/antigravity/acp-profiles.json",
        ),
        ("grep", "path", "/state/antigravity-oauth-token"),
        ("glob", "pattern", "**/acp-profiles.json"),
        ("glob", "pattern", "**/.ssh/id_rs?"),
        ("glob", "pattern", "/home/u/.aws/credentials*"),
        ("code_intel", "path", "\"/home/u/.ssh/id_rsa\""),
        ("code_map", "query", "antigravity-accounts.json"),
        ("job", "command", "cat ~/.ssh/id_ed25519"),
        ("job", "prompt", "inspect .aws/credentials"),
        ("webfetch", "url", "file:///home/u/.ssh/id_rsa"),
    ] {
        let mut m = Map::new();
        m.insert(field.to_owned(), Value::String(val.to_owned()));
        assert!(
            pre_tool_use_secret_guard(tool, &m).is_err(),
            "{tool} must block {val}"
        );
    }

    let mut sym = Map::new();
    sym.insert(
        "edits".to_owned(),
        Value::Array(vec![serde_json::json!({
            "file": "/home/u/.ssh/id_rsa",
            "symbol": "x"
        })]),
    );
    assert!(pre_tool_use_secret_guard("symbol_edit", &sym).is_err());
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
