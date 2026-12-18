//! Verification command classification corpus (wrappers, pipelines, scripts
//! and metadata overrides). See `docs/34-mission-runtime.md` §4.3.1.

use serde_json::{Map, Value, json};

use super::*;

fn metadata(value: &Value) -> Map<String, Value> {
    value.as_object().expect("object metadata").clone()
}

#[test]
fn classifies_wrapped_verification_commands() {
    for command in [
        "cargo test",
        "cargo check -p escape-runtime --all-targets",
        "cargo clippy --workspace -- -D warnings",
        "cargo +nightly nextest run",
        "flock /tmp/lock cargo test",
        "flock -n -w 5 /tmp/lock cargo test",
        "flock /tmp/lock -c 'cargo test --workspace'",
        "flock -x /tmp/lock -- env RUST_BACKTRACE=1 cargo test",
        "timeout --preserve-status 60 cargo test",
        "timeout -k 5 -s TERM 60 cargo check",
        "timeout --kill-after=5 --signal=KILL 60 cargo test",
        "env -u ESCAPE_WEB_DIST cargo test",
        "env --unset FOO RUST_BACKTRACE=1 cargo check",
        "env -- FOO=1 nice -n 5 cargo test",
        "nice --adjustment 10 cargo test",
        "bash -lc 'cargo test --workspace'",
        "sh -c 'cargo check'",
        "zsh -ec 'cargo test'",
        "dash -xec 'cargo clippy'",
        "xargs cargo test",
        "xargs -I {} cargo test {}",
        "xargs --max-args=1 cargo test",
        "bash scripts/verify.sh",
        "sh ./verify.sh",
        "scripts/verify.sh",
        "./verify.sh",
        "bash scripts/run-tests.sh",
        "python scripts/check.py",
        "node scripts/verify.mjs",
        "RUST_BACKTRACE=1 timeout 30 env FOO=bar cargo test 2>&1 | tail -n 50",
        "cargo check && cargo test",
        "cd sub && cargo test",
    ] {
        assert!(
            is_verification_command(command),
            "expected verification: {command}"
        );
    }
}

#[test]
fn rejects_non_verification_commands() {
    for command in [
        "ls -la",
        "git status",
        "echo cargo test ok",
        "grep 'cargo test' README.md",
        "python scripts/helper.py",
        "bash scripts/helper.sh",
        "xargs echo cargo test",
        "flock /tmp/lock echo cargo test",
        "timeout 10 echo cargo test",
        "nice -n 5 git status",
        "env FOO=1 ls",
        "cat >> output.log",
        "node scripts/helper.mjs",
        "bash scripts/server.sh",
        "./scripts/dev.sh",
    ] {
        assert!(
            !is_verification_command(command),
            "expected non-verification: {command}"
        );
    }
}

#[test]
fn metadata_override_marks_verification_and_carries_scope() {
    let simple = metadata(&json!({"verification": true}));
    assert!(command_is_verification("scripts/custom.sh", Some(&simple)));
    assert!(verification_override(Some(&simple)).is_some());

    let object = metadata(&json!({
        "verification": {
            "verification": true,
            "repoRoot": "/tmp/repo",
            "snapshotHash": "abc123",
            "scope": "paths",
            "paths": ["src/"],
            "recipeID": "unit"
        }
    }));
    let parsed = verification_override(Some(&object)).expect("override");
    assert_eq!(parsed.repo_root.as_deref(), Some("/tmp/repo"));
    assert_eq!(parsed.snapshot_hash.as_deref(), Some("abc123"));
    assert_eq!(parsed.scope, Some(escape_types::VerifyScope::Paths));
    assert_eq!(parsed.paths, Some(vec!["src/".to_owned()]));
    assert_eq!(parsed.recipe_id.as_deref(), Some("unit"));
    assert!(command_is_verification("anything at all", Some(&object)));

    let nested = metadata(&json!({
        "job": {
            "id": "job_1",
            "command": "custom",
            "state": {"state": "succeeded", "exit": 0},
            "metadata": {"verification": {"scope": "subtree", "snapshotHash": "snap"}}
        }
    }));
    let nested_override = verification_override(Some(&nested)).expect("nested override");
    assert_eq!(
        nested_override.scope,
        Some(escape_types::VerifyScope::Subtree)
    );
    assert_eq!(nested_override.snapshot_hash.as_deref(), Some("snap"));
    assert!(command_is_verification("custom", Some(&nested)));

    let false_override = metadata(&json!({"verification": false}));
    assert!(verification_override(Some(&false_override)).is_none());
    assert!(!command_is_verification("ls", Some(&false_override)));
}
