//! Hermetic end-to-end tests for `code_map`'s ripwire delegation.
//!
//! `#![forbid(unsafe_code)]` is workspace policy, and edition 2024 makes
//! `std::env::set_var` unsafe, so this file never mutates its own environment.
//! Instead the parent test re-executes **this same test binary** with the
//! environment it needs (`RIPWIRE_PATH`, `PATH`, `HOME`,
//! `ESCAPE_RIPWIRE_TIMEOUT_MS`) and reads a JSON marker from the child's
//! stdout. `code_map_ripwire_child_harness` is the child side; it no-ops in a
//! normal run.
//!
//! Every ripwire "binary" is a shell script written into a temp dir, so the
//! suite passes on a machine without ripwire and cannot accidentally exercise
//! a real install.
//!
//! The argv assertions lock the measured ripwire 0.6.8 contract:
//!
//! - `--for` ignores `--max-tokens` and `--top-k` (both only warn on stderr)
//!   and reads `--token-budget`.
//! - the default map reads `--max-tokens` and `--top-k`.

#![cfg(unix)]

#[path = "code_map_ripwire/delegation.rs"]
mod delegation;
#[path = "code_map_ripwire/fake_mcp.rs"]
mod fake_mcp;
#[path = "code_map_ripwire/harness.rs"]
mod harness;
#[path = "code_map_ripwire/scenarios.rs"]
mod scenarios;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use escape_tools::{CodeMapTool, Tool};

use fake_mcp::build_fake_mcp_script;
use harness::{RESULT_MARKER, ctx, format_payload, run_child_scenario, script, seed_source};
use scenarios::run_harness_scenario;

#[tokio::test]
async fn code_map_mcp_persistent_pool_and_all_operations() {
    let fixtures = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    seed_source(work.path());
    fs::write(
        work.path().join("extra.rs"),
        "pub fn caller_fn() {\n    internal_worker();\n}\n",
    )
    .unwrap();
    let spawn_log = fixtures.path().join("mcp_spawns.log");
    let legend_log = fixtures.path().join("mcp_legends.log");
    let for_args_log = fixtures.path().join("mcp_for_args.log");

    let mcp_script = script(
        fixtures.path(),
        "ripwire-mcp-fake",
        &build_fake_mcp_script(&spawn_log, &legend_log, &for_args_log, work.path()),
    );

    let out = run_child_scenario(&[
        ("CM_WORKDIR", Some(work.path())),
        ("CM_SCENARIO", Some(Path::new("mcp_persistent_ops"))),
        ("RIPWIRE_PATH", Some(mcp_script.as_path())),
    ]);
    assert!(out.ok, "mcp persistent scenario failed: {:?}", out.error);
    assert_eq!(out.metadata["spawns"], Value::Null);
    let spawns = fs::read_to_string(&spawn_log).unwrap();
    assert_eq!(
        spawns.lines().count(),
        1,
        "MCP daemon must spawn once per root"
    );
    let legends = fs::read_to_string(&legend_log).unwrap();
    assert_eq!(
        legends.lines().collect::<Vec<_>>(),
        vec!["ripwire://legend-dict/full"]
    );
    let for_keys = fs::read_to_string(&for_args_log).unwrap();
    assert!(
        !for_keys.contains("\"limit\""),
        "MCP `for` must omit `limit` to avoid candidate-page truncation: {for_keys}"
    );
}

#[tokio::test]
async fn code_intel_requires_ripwire_when_auto_install_disabled() {
    let empty_dir = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    fs::create_dir_all(work.path().join("src")).unwrap();
    fs::create_dir_all(work.path().join("tests")).unwrap();
    seed_source(&work.path().join("src"));
    fs::write(
        work.path().join("src/caller.rs"),
        "pub fn api_entry() {\n    // comment\n    internal_worker();\n}\n",
    )
    .unwrap();
    fs::write(
        work.path().join("tests/api_test.rs"),
        "#[test]\nfn test_api_entry() {\n    api_entry();\n}\n",
    )
    .unwrap();

    let not_exec = empty_dir.path().join("ripwire");
    fs::write(&not_exec, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&not_exec).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&not_exec, perms).unwrap();

    let out = run_child_scenario(&[
        ("CM_WORKDIR", Some(work.path())),
        ("CM_SCENARIO", Some(Path::new("missing_ripwire_all_ops"))),
        ("RIPWIRE_PATH", Some(not_exec.as_path())),
        ("ESCAPE_DATA_DIR", Some(empty_dir.path())),
        ("HOME", Some(empty_dir.path())),
        ("PATH", Some(empty_dir.path())),
        ("ESCAPE_RIPWIRE_AUTO_INSTALL", Some(Path::new("0"))),
    ]);
    assert!(out.ok, "missing-ripwire scenario failed: {:?}", out.error);
}

#[tokio::test]
async fn code_map_scip_overlay_launches_daemon_with_scip_flag() {
    let fixtures = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    seed_source(work.path());
    fs::write(work.path().join("index.scip"), b"fake-scip-bytes").unwrap();
    let argv_log = fixtures.path().join("scip_argv.log");

    let mcp_script = script(
        fixtures.path(),
        "ripwire-scip-fake",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys

with open({argv_log:?}, "a") as f:
    f.write(" ".join(sys.argv[1:]) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}), flush=True)
    elif method == "resources/read":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":msg["params"]["uri"],"text":"dict"}}]}}}}), flush=True)
    elif method == "tools/call":
        txt = '<impact><s t="fn" n="caller_fn" p="extra.rs:1" d="1"/></impact>'
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":txt}}],"isError":False}}}}), flush=True)
"#,
            argv_log = argv_log.to_string_lossy().into_owned(),
        ),
    );

    let out = run_child_scenario(&[
        ("CM_WORKDIR", Some(work.path())),
        ("CM_SCENARIO", Some(Path::new("scip_overlay"))),
        ("RIPWIRE_PATH", Some(mcp_script.as_path())),
    ]);
    assert!(out.ok, "scip overlay scenario failed: {:?}", out.error);
    let logged = fs::read_to_string(&argv_log).unwrap();
    assert!(
        logged.contains("--scip="),
        "expected --scip=<path> in daemon argv: {logged}"
    );
}

/// Child side of the re-exec harness. Runs one `code_map` call (or a multi-step
/// scenario when `CM_SCENARIO` is set) under whatever environment the parent
/// supplied and prints a single JSON marker line. No-ops in a normal test run.
#[tokio::test]
async fn code_map_ripwire_child_harness() {
    let Some(workdir) = std::env::var_os("CM_WORKDIR") else {
        return;
    };
    let directory = PathBuf::from(workdir);
    if let Ok(scenario) = std::env::var("CM_SCENARIO") {
        let outcome = run_harness_scenario(&directory, &scenario).await;
        let payload = match outcome {
            Ok(meta) => {
                json!({ "ok": true, "output": "ok", "metadata": meta, "error": Value::Null })
            }
            Err(err) => json!({ "ok": false, "output": "", "metadata": Value::Null, "error": err }),
        };
        println!("{RESULT_MARKER}{payload}");
        return;
    }

    let query = std::env::var("CM_QUERY").ok();
    let mut input = json!({"operation": "map", "limit": 7, "max_tokens": 1200});
    if let Some(query) = &query {
        input["query"] = json!(query);
    }

    let outcome = CodeMapTool.execute(&ctx(&directory), input).await;
    let payload = format_payload(outcome);
    println!("{RESULT_MARKER}{payload}");
}
