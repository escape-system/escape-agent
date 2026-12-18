//! Hermetic end-to-end tests for the `ripwire` 0.6.8 extensions in
//! `code_map` and `symbol_edit(operation="plan")`.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

use escape_tools::{CodeMapTool, SymbolEditTool, Tool, ToolContext};

const CHILD_TEST: &str = "code_map_ripwire_v2_child_runner";
const MARKER: &str = "CM_V2_RESULT:";

fn make_ctx(dir: &Path) -> ToolContext {
    ToolContext {
        session_id: "ses_v2".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, body).unwrap();
    let mut perms = fs::metadata(&p).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&p, perms).unwrap();
    p
}

fn seed_repo(dir: &Path) {
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        dir.join("docs/auth.md"),
        "# Auth Architecture\n\nOAuth tokens use KeyPool rotation per key.\n",
    )
    .unwrap();
    fs::write(
        dir.join("lib.rs"),
        r"
pub fn helper(v: i32) -> i32 {
    v + 1
}

pub fn worker(x: i32) -> i32 {
    // caller note: helper(x)
    helper(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_works() {
        assert_eq!(worker(2), 3);
    }
}
",
    )
    .unwrap();
    fs::write(
        dir.join("other.rs"),
        "pub fn extra(a: i32) -> i32 {\n    a * 2\n}\n",
    )
    .unwrap();
}

fn run_in_child(
    work: &Path,
    tool_name: &str,
    payload: &Value,
    ripwire_path: Option<&Path>,
    path_env: Option<&str>,
) -> Value {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = Command::new(exe);
    cmd.arg(CHILD_TEST)
        .arg("--exact")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env("HOME", work)
        .env("V2_WORK", work)
        .env("V2_TOOL", tool_name)
        .env("V2_INPUT", payload.to_string());
    match ripwire_path {
        Some(p) => {
            cmd.env("RIPWIRE_PATH", p);
        }
        None => {
            cmd.env_remove("RIPWIRE_PATH");
        }
    }
    if let Some(pe) = path_env {
        cmd.env("PATH", pe);
    }
    let out = cmd.output().expect("spawn child test");
    assert!(
        out.status.success(),
        "child failed: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .find_map(|l| {
            let idx = l.find(MARKER)?;
            let rest = &l[idx + MARKER.len()..];
            let end = rest.rfind('}')?;
            Some(&rest[..=end])
        })
        .unwrap_or_else(|| panic!("missing marker in stdout:\n{stdout}"));
    serde_json::from_str(line).expect("child JSON marker")
}

fn v2_cli_cases() -> Vec<(&'static str, Value, Vec<&'static str>)> {
    vec![
        (
            "code_map",
            json!({ "operation": "recall", "query": "OAuth KeyPool", "max_tokens": 900 }),
            vec!["--recall=OAuth KeyPool", "--max-tokens=900"],
        ),
        (
            "code_map",
            json!({
                "operation": "pattern",
                "query": "grep:helper(",
                "and": "x",
                "not": "//",
                "grep_in": "code",
                "context_lines": 2,
                "limit": 15
            }),
            vec![
                "--grep=helper(",
                "--handles",
                "--and=x",
                "--not=//",
                "--grep-in=code",
                "--grep-context=2",
                "--limit=15",
            ],
        ),
        (
            "code_map",
            json!({ "operation": "pattern", "query": "helper($X)", "limit": 10 }),
            vec!["--pattern=helper($X)", "--handles", "--limit=10"],
        ),
        (
            "code_map",
            json!({ "operation": "safe_delete", "query": "helper", "limit": 12 }),
            vec!["--safe-delete=helper", "--limit=12"],
        ),
        (
            "code_map",
            json!({ "operation": "pr_context", "query": "origin/main", "max_tokens": 1500 }),
            vec!["--pr-context=origin/main", "--token-budget=1500"],
        ),
        (
            "code_map",
            json!({ "operation": "plan_lanes", "queries": ["auth module", "ui panel"] }),
            vec!["--plan-lanes", "--brief=", "BRIEF=auth module|ui panel|"],
        ),
        (
            "code_map",
            json!({ "operation": "plan_lanes", "query": "Split engine", "partitions": 3 }),
            vec!["--plan-lanes=3", "--task=Split engine"],
        ),
        (
            "code_map",
            json!({ "operation": "exercises", "path": "lib.rs", "limit": 20 }),
            vec!["--exercises=lib.rs", "--limit=20"],
        ),
        (
            "code_map",
            json!({ "operation": "layout", "query": "affinity:Foo" }),
            vec!["--field-affinity=Foo"],
        ),
        (
            "code_intel",
            json!({ "operation": "overview", "query": "mermaid" }),
            vec!["--mermaid"],
        ),
        (
            "code_intel",
            json!({ "operation": "overview", "query": "tree", "limit": 25 }),
            vec!["--tree"],
        ),
    ]
}

fn v2_pack_and_edit_cli_cases() -> Vec<(&'static str, Value, Vec<&'static str>)> {
    vec![
        (
            "code_map",
            json!({
                "operation": "pack_task",
                "query": "worker helper",
                "adaptive": true,
                "with_graph": true,
                "sections": true,
                "max_tokens": 1100
            }),
            vec![
                "--for=worker helper",
                "--token-budget=1100",
                "--adaptive",
                "--with-graph",
                "--sections=lego,compose",
            ],
        ),
        (
            "symbol_edit",
            json!({
                "operation": "plan",
                "dry_run": true,
                "edits": [
                    { "operation": "replace", "symbol": "helper", "path": "lib.rs", "content": "pub fn helper(v: i32) -> i32 { v + 2 }" },
                    { "operation": "insert_after", "symbol": "extra", "path": "other.rs", "content": "// done" }
                ]
            }),
            vec![
                "--edit-plan=",
                "--dry-run",
                "\"replace_symbol_body\"",
                "\"insert_after_symbol\"",
            ],
        ),
    ]
}

#[tokio::test]
async fn code_map_ripwire_v2_cli_contracts() {
    let fx = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    seed_repo(work.path());

    // Fake ripwire binary echoing exact argv + edit-plan payload when present.
    let bin = write_script(
        fx.path(),
        "fake-ripwire",
        r#"#!/bin/sh
echo "ARGV=$*"
for a in "$@"; do
  case "$a" in
    --brief=*)
      printf 'BRIEF='
      while IFS= read -r line; do printf '%s|' "$line"; done < "${a#--brief=}"
      printf '\n'
      ;;
    --edit-plan=*)
      printf 'EDIT_PLAN='
      while IFS= read -r line; do printf '%s' "$line"; done < "${a#--edit-plan=}"
      printf '\n'
      ;;
  esac
done
"#,
    );

    for (tool, input, needles) in v2_cli_cases()
        .into_iter()
        .chain(v2_pack_and_edit_cli_cases())
    {
        let res = run_in_child(work.path(), tool, &input, Some(&bin), Some(""));
        assert!(res["ok"].as_bool().unwrap(), "case failed: {res}");
        let text = res["output"].as_str().unwrap();
        if input["operation"] == "overview" && input["query"] == "tree" {
            assert!(
                !text.contains("--top-k="),
                "overview(tree) must not pass --top-k to ripwire: {text}"
            );
        }
        for needle in needles {
            assert!(
                text.contains(needle),
                "expected `{needle}` in output for {input}:\n{text}"
            );
        }
    }

    let scoped_pattern = run_in_child(
        work.path(),
        "code_map",
        &json!({
            "operation": "pattern",
            "query": "grep:KeyPool",
            "path": "docs"
        }),
        Some(&bin),
        Some(""),
    );
    assert!(
        scoped_pattern["ok"].as_bool().unwrap(),
        "scoped pattern failed: {scoped_pattern}"
    );
    let scoped_out = scoped_pattern["output"].as_str().unwrap();
    assert!(
        !scoped_out.contains("--in="),
        "pattern must not pass --in= to ripwire outside churn-decay: {scoped_out}"
    );
    assert!(
        scoped_out.contains("docs") && scoped_out.contains("--grep=KeyPool"),
        "expected positional path scope and --grep flag: {scoped_out}"
    );
}

#[tokio::test]
async fn code_map_and_symbol_edit_v2_native_fallbacks() {
    let work = TempDir::new().unwrap();
    seed_repo(work.path());
    let missing = work.path().join("no-such-ripwire");

    let recall = run_in_child(
        work.path(),
        "code_map",
        &json!({ "operation": "recall", "query": "KeyPool rotation" }),
        Some(&missing),
        Some(""),
    );
    assert!(recall["ok"].as_bool().unwrap());
    assert!(recall["output"].as_str().unwrap().contains("docs/auth.md"));

    let pattern = run_in_child(
        work.path(),
        "code_map",
        &json!({ "operation": "pattern", "query": "grep:helper(", "and": "x", "not": "//" }),
        Some(&missing),
        Some(""),
    );
    assert!(pattern["ok"].as_bool().unwrap());
    let pat_out = pattern["output"].as_str().unwrap();
    assert!(pat_out.contains("helper(x)"));
    assert!(!pat_out.contains("caller note"));

    let gate = run_in_child(
        work.path(),
        "code_map",
        &json!({ "operation": "verify", "query": "test_gate:lib.rs" }),
        Some(&missing),
        Some(""),
    );
    assert!(gate["ok"].as_bool().unwrap(), "gate failed: {gate}");
    assert_eq!(gate["metadata"]["engine"], "native");

    // Atomic dry-run leaves files untouched.
    let dry = run_in_child(
        work.path(),
        "symbol_edit",
        &json!({
            "operation": "plan",
            "dry_run": true,
            "edits": [
                { "operation": "replace", "symbol": "helper", "path": "lib.rs", "content": "pub fn helper(v: i32) -> i32 { v + 9 }" },
                { "operation": "replace", "symbol": "extra", "path": "other.rs", "content": "pub fn extra(a: i32) -> i32 { a * 3 }" }
            ]
        }),
        Some(&missing),
        Some(""),
    );
    assert!(dry["ok"].as_bool().unwrap(), "dry failed: {dry}");
    assert!(
        fs::read_to_string(work.path().join("lib.rs"))
            .unwrap()
            .contains("v + 1")
    );

    // Atomic apply writes both files cleanly.
    let applied = run_in_child(
        work.path(),
        "symbol_edit",
        &json!({
            "operation": "plan",
            "dry_run": false,
            "edits": [
                { "operation": "replace", "symbol": "helper", "path": "lib.rs", "content": "pub fn helper(v: i32) -> i32 { v + 9 }" },
                { "operation": "replace", "symbol": "extra", "path": "other.rs", "content": "pub fn extra(a: i32) -> i32 { a * 3 }" }
            ]
        }),
        Some(&missing),
        Some(""),
    );
    assert!(applied["ok"].as_bool().unwrap(), "apply failed: {applied}");
    assert!(
        fs::read_to_string(work.path().join("lib.rs"))
            .unwrap()
            .contains("v + 9")
    );
    assert!(
        fs::read_to_string(work.path().join("other.rs"))
            .unwrap()
            .contains("a * 3")
    );

    // Overlapping edits in the same file fail without corrupting anything.
    let overlap = run_in_child(
        work.path(),
        "symbol_edit",
        &json!({
            "operation": "plan",
            "edits": [
                { "operation": "replace", "symbol": "helper", "path": "lib.rs", "content": "pub fn helper(v: i32) -> i32 { 0 }" },
                { "operation": "insert_after", "symbol": "helper", "path": "lib.rs", "content": "// conflict" }
            ]
        }),
        Some(&missing),
        Some(""),
    );
    assert!(!overlap["ok"].as_bool().unwrap());
    assert!(
        overlap["error"]
            .as_str()
            .unwrap()
            .contains("Overlapping edit plan")
    );
}

#[tokio::test]
async fn code_map_ripwire_v2_child_runner() {
    let Ok(work) = std::env::var("V2_WORK") else {
        return;
    };
    let tool = std::env::var("V2_TOOL").unwrap();
    let input: Value = serde_json::from_str(&std::env::var("V2_INPUT").unwrap()).unwrap();
    let ctx = make_ctx(Path::new(&work));
    let res = match tool.as_str() {
        "code_map" | "code_intel" => CodeMapTool.execute(&ctx, input).await,
        "symbol_edit" => SymbolEditTool.execute(&ctx, input).await,
        other => panic!("unknown tool {other}"),
    };
    let payload = match res {
        Ok(ok) => json!({ "ok": true, "output": ok.output, "metadata": ok.metadata }),
        Err(err) => {
            json!({ "ok": false, "output": "", "metadata": Value::Null, "error": err.to_string() })
        }
    };
    println!("{MARKER}{payload}");
}
