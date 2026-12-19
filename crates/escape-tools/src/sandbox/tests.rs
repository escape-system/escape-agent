#[cfg(unix)]
use std::path::Path;

use serde_json::{Map, Value};

use super::*;

#[cfg(unix)]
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

#[cfg(unix)]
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
        Value::String("/home/user/.config/escape-agent/antigravity-accounts.json".to_owned()),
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
        ("job", "command", "cat ~/.ssh/id_ed25519"),
        ("webfetch", "url", "file:///home/u/.ssh/id_rsa"),
    ] {
        let mut m = Map::new();
        m.insert(field.to_owned(), Value::String(val.to_owned()));
        assert!(
            pre_tool_use_secret_guard(tool, &m).is_err(),
            "{tool} must block {val}"
        );
    }

    // Queries, prompts and regex patterns are not path operands.
    let mut query = Map::new();
    query.insert(
        "query".to_owned(),
        Value::String("antigravity-accounts.json".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("code_map", &query).is_ok());
    let mut prompt = Map::new();
    prompt.insert(
        "prompt".to_owned(),
        Value::String("inspect .aws/credentials".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("job", &prompt).is_ok());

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
fn secret_guard_regression_allows_workspace_globs_patterns_and_prose() {
    let shell = |command: &str| {
        let mut input = Map::new();
        input.insert("command".to_owned(), Value::String(command.to_owned()));
        pre_tool_use_secret_guard("shell", &input)
    };
    for command in [
        "ls -la /usr/local/bin/opencode*",
        "ls escape*",
        "find . -name 'opencode*'",
        "grep 'escape\\.db' src/lib.rs",
        "echo 'inspect ~/.aws/credentials'",
        "cat <<'EOF'\nsee ~/.ssh/id_rsa and .aws/credentials\nescape.db\nEOF",
    ] {
        assert!(shell(command).is_ok(), "shell must allow: {command}");
    }

    for pattern in [
        "opencode*",
        "escape*",
        "**/escape*",
        "crates/escape*",
        "src/**/*.rs",
    ] {
        let mut input = Map::new();
        input.insert("pattern".to_owned(), Value::String(pattern.to_owned()));
        assert!(
            pre_tool_use_secret_guard("glob", &input).is_ok(),
            "glob must allow workspace pattern: {pattern}"
        );
    }

    let mut grep_input = Map::new();
    grep_input.insert(
        "pattern".to_owned(),
        Value::String("escape\\.db".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("grep", &grep_input).is_ok());

    let mut prompt_input = Map::new();
    prompt_input.insert(
        "prompt".to_owned(),
        Value::String("inspect ~/.aws/credentials and escape.db in the workspace".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("job", &prompt_input).is_ok());

    let mut query_input = Map::new();
    query_input.insert(
        "query".to_owned(),
        Value::String("antigravity-accounts.json".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("code_map", &query_input).is_ok());
}

fn map_with(field: &str, value: &str) -> Map<String, Value> {
    let mut input = Map::new();
    input.insert(field.to_owned(), Value::String(value.to_owned()));
    input
}

#[test]
fn secret_guard_blocks_exact_protected_paths_and_quoted_forms() {
    for (tool, field, val) in [
        ("read", "path", "escape.db"),
        ("read", "path", "~/.aws/credentials"),
        ("read", "path", "$HOME/.aws/config"),
        ("write", "path", "/home/u/.netrc"),
        ("edit", "path", "..//.ssh/id_ed25519"),
        ("read", "path", "\"/home/u/.ssh/id_rsa\""),
        ("read", "path", "'~/.local/share/escape-agent/escape.db'"),
        ("read", "path", "opencode-rust.db"),
    ] {
        let input = map_with(field, val);
        assert!(
            pre_tool_use_secret_guard(tool, &input).is_err(),
            "{tool} must block {val}"
        );
    }
}

#[test]
fn secret_guard_shell_operands_block_file_positions_only() {
    for command in [
        "cat ~/.ssh/id_rsa",
        "cat \"$HOME/.aws/credentials\"",
        "cat '..//.ssh/id_ed25519'",
        "cat escape\\.db",
        "sqlite3 ~/.local/share/escape-agent/escape.db",
        "ls ~/.ssh/id_*",
        "ls **/.aws/credentials",
        "find . -name escape.db",
        "echo data > ~/.ssh/id_rsa",
        "bash -c 'cat ~/.aws/credentials'",
        "sh -lc \"grep x ~/.ssh/id_rsa\"",
        "sudo cat ~/.ssh/id_rsa",
        "timeout 5 cat ~/.ssh/id_rsa",
        "env FOO=1 cat ~/.aws/credentials",
        "nice -n 5 cat ~/.netrc",
        "flock /tmp/lock cat ~/.netrc",
        "xargs cat ~/.ssh/id_rsa",
        "grep root ~/.ssh/id_rsa",
        "python3 -c 'print(1)' ~/.ssh/id_rsa",
        "echo $(cat ~/.ssh/id_rsa)",
    ] {
        let input = map_with("command", command);
        assert!(
            pre_tool_use_secret_guard("shell", &input).is_err(),
            "shell must block: {command}"
        );
    }

    for command in [
        "cat src/lib.rs",
        "grep escape.db src/lib.rs",
        "grep -e escape.db src/lib.rs",
        "git log --grep=escape.db",
        "git commit -m \"escape.db\"",
        "rg 'escape\\.db' src",
        "sed 's/escape.db/x/' src/lib.rs",
        "awk '{print \"escape.db\"}' src/lib.rs",
        "find . -name 'escape*'",
        "curl https://example.com/escape.db",
        "file src/lib.rs",
    ] {
        let input = map_with("command", command);
        assert!(
            pre_tool_use_secret_guard("shell", &input).is_ok(),
            "shell must allow: {command}"
        );
    }
}

#[cfg(unix)]
#[test]
fn secret_guard_blocks_symlink_operands() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = dir.path().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let target = ssh.join("id_rsa");
    std::fs::write(&target, "secret").unwrap();
    let link = dir.path().join("innocent.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let read_input = map_with("path", &link.to_string_lossy());
    assert!(pre_tool_use_secret_guard("read", &read_input).is_err());

    let shell_input = map_with("command", &format!("cat {}", link.display()));
    assert!(pre_tool_use_secret_guard("shell", &shell_input).is_err());
}

#[test]
fn secret_guard_returns_structured_denials() {
    let input = map_with("path", "/home/user/.ssh/id_rsa");
    let denial = pre_tool_use_secret_guard_denial("read", &input).unwrap_err();
    assert_eq!(denial.reason_code, "protected_artifact");
    assert_eq!(denial.action, "fs.read");
    assert_eq!(denial.resource, "/home/user/.ssh/id_rsa");
    assert_eq!(denial.tool.as_deref(), Some("read"));
    assert_eq!(denial.source, "sandbox");
    assert_eq!(denial.alternative.kind, "none");
    assert_eq!(
        denial.alternative.description,
        "Protected credential artifacts cannot be accessed by tools."
    );
    assert!(denial.alternative.tool.is_none());
    assert_eq!(
        denial.message,
        "Blocked by deterministic pre_tool_use policy: tool `read` may not access protected credential artifact `.ssh/id_`."
    );
    assert_eq!(
        pre_tool_use_secret_guard("read", &input).unwrap_err(),
        denial.message
    );
    let json = serde_json::to_value(&denial).unwrap();
    assert_eq!(json["reasonCode"], "protected_artifact");
    assert_eq!(json["alternative"]["kind"], "none");
    assert!(!json.to_string().contains("null"));

    let write_denial =
        pre_tool_use_secret_guard_denial("write", &map_with("path", "escape.db")).unwrap_err();
    assert_eq!(write_denial.action, "fs.write");
    assert_eq!(write_denial.resource, "escape.db");

    let shell_denial =
        pre_tool_use_secret_guard_denial("shell", &map_with("command", "cat ~/.ssh/id_rsa"))
            .unwrap_err();
    assert_eq!(shell_denial.action, "process.exec");
    assert_eq!(shell_denial.resource, "~/.ssh/id_rsa");
    assert_eq!(shell_denial.source, "sandbox");

    let glob_denial =
        pre_tool_use_secret_guard_denial("glob", &map_with("pattern", "**/.aws/credentials"))
            .unwrap_err();
    assert_eq!(glob_denial.action, "fs.search");
    assert_eq!(glob_denial.resource, "**/.aws/credentials");
}

#[test]
fn secret_guard_blocks_windows_paths_in_shell_commands() {
    for command in [
        r"cat C:\Users\u\.ssh\id_rsa",
        r#"cat "C:\Users\u\.ssh\id_rsa""#,
        r"type %USERPROFILE%\.aws\credentials",
        r"type $USERPROFILE\.aws\credentials",
        r"dir C:\Users\u\.ssh\id_*",
        r"cmd /c type C:\Users\u\.ssh\id_rsa",
        r#""C:\Program Files\Git\bin\bash.exe" -c 'cat ~/.ssh/id_rsa'"#,
        r"select-string C:\Users\u\.aws\config",
    ] {
        let input = map_with("command", command);
        assert!(
            pre_tool_use_secret_guard("shell", &input).is_err(),
            "shell must block Windows protected path: {command}"
        );
    }

    for command in [
        r"cat C:\repo\crates\escape\src\lib.rs",
        r"type C:\repo\README.md",
        r"dir %USERPROFILE%\project\opencode*",
        r"git status --short C:\repo\src",
    ] {
        let input = map_with("command", command);
        assert!(
            pre_tool_use_secret_guard("shell", &input).is_ok(),
            "shell must allow workspace Windows path: {command}"
        );
    }
}

#[test]
fn secret_guard_patch_scans_headers_not_hunk_bodies() {
    for patch in [
        "*** Begin Patch\n*** Update File: ~/.aws/credentials\n@@\n-a\n+b\n*** End Patch",
        "*** Begin Patch\n*** Add File: /tmp/escape.db\n+x\n*** End Patch",
        "*** Begin Patch\n*** Update File: src/lib.rs\n*** Move to: /home/u/.ssh/id_rsa\n*** End Patch",
        "--- a/src/lib.rs\n+++ b/.ssh/id_ed25519\n@@ -1 +1 @@\n-a\n+b\n",
    ] {
        let input = map_with("patchText", patch);
        assert!(
            pre_tool_use_secret_guard("patch", &input).is_err(),
            "patch must block:\n{patch}"
        );
    }
    let allowed = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-const NOTE: &str = \"escape.db\";\n+// mentions ~/.aws/credentials and .ssh/id_rsa prose\n*** End Patch";
    assert!(pre_tool_use_secret_guard("patch", &map_with("patchText", allowed)).is_ok());
}

#[test]
fn secret_guard_symbol_edit_targets_not_symbol_or_content() {
    let mut top = Map::new();
    top.insert(
        "target".to_owned(),
        Value::String("/home/u/.ssh/id_rsa".to_owned()),
    );
    assert!(pre_tool_use_secret_guard("symbol_edit", &top).is_err());

    let mut edits = Map::new();
    edits.insert(
        "edits".to_owned(),
        serde_json::json!([{ "file": "~/.aws/credentials", "symbol": "x" }]),
    );
    assert!(pre_tool_use_secret_guard("symbol_edit", &edits).is_err());

    let allowed = serde_json::json!({
        "symbol": "~/.ssh/id_rsa",
        "content": "let note = \"escape.db ~/.aws/credentials\";"
    });
    assert!(pre_tool_use_secret_guard("symbol_edit", allowed.as_object().unwrap()).is_ok());
}

#[test]
fn secret_guard_code_intel_scans_paths_not_queries() {
    assert!(
        pre_tool_use_secret_guard("code_intel", &map_with("path", "/home/u/.ssh/id_rsa")).is_err()
    );
    let mut files = Map::new();
    files.insert(
        "files".to_owned(),
        serde_json::json!(["src/lib.rs", "~/.aws/credentials"]),
    );
    assert!(pre_tool_use_secret_guard("code_intel", &files).is_err());
    let mut paths = Map::new();
    paths.insert(
        "paths".to_owned(),
        serde_json::json!(["src/**/*.rs", "**/.aws/credentials"]),
    );
    assert!(pre_tool_use_secret_guard("code_intel", &paths).is_err());
    for field in ["query", "pattern", "grep_in"] {
        assert!(
            pre_tool_use_secret_guard(
                "code_map",
                &map_with(field, "antigravity-accounts.json escape.db .ssh/id_rsa")
            )
            .is_ok(),
            "code_map must allow {field}"
        );
    }
}

#[test]
fn secret_guard_glob_and_grep_field_policy() {
    assert!(pre_tool_use_secret_guard("glob", &map_with("path", "~/.ssh/id_rsa")).is_err());
    for pattern in [
        "**/.aws/credentials",
        "~/.ssh/id_*",
        "**/acp-profiles.json",
        "escape.db",
    ] {
        assert!(
            pre_tool_use_secret_guard("glob", &map_with("pattern", pattern)).is_err(),
            "glob must block {pattern}"
        );
    }
    for pattern in [
        "opencode*",
        "escape*",
        "**/escape*",
        "crates/escape*",
        "*.rs",
    ] {
        assert!(
            pre_tool_use_secret_guard("glob", &map_with("pattern", pattern)).is_ok(),
            "glob must allow {pattern}"
        );
    }
    assert!(
        pre_tool_use_secret_guard("grep", &map_with("path", "/home/u/.aws/credentials")).is_err()
    );
    assert!(
        pre_tool_use_secret_guard("grep", &map_with("include", "**/.aws/credentials")).is_err()
    );
    assert!(pre_tool_use_secret_guard("grep", &map_with("include", "opencode*")).is_ok());
    assert!(pre_tool_use_secret_guard("grep", &map_with("pattern", "escape\\.db")).is_ok());
    assert!(
        pre_tool_use_secret_guard("grep", &map_with("pattern", "antigravity-accounts.json"))
            .is_ok()
    );
}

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
