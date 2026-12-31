//! Lazy, bounded persistent `ripwire --mcp` daemon pool.
//!
//! Spawning `ripwire <root>` per invocation reloads the workspace graph from
//! disk (180–560 ms) and repeats 1–2 KB of XML legend definitions per response.
//! Keeping up to `MAX_DAEMONS` warm `ripwire --mcp` stdio children after first
//! use and reading `ripwire://legend-dict/full` once per session eliminates both
//! costs while keeping boot idle RSS at zero and automatically reflecting new
//! on-disk edits on subsequent queries.

mod client;
mod daemon;
mod pool;
mod wire;

#[cfg(all(test, unix))]
pub(super) use self::client::call_mcp_tool;
pub(crate) use self::client::{call_mcp_tool_with_scip, call_mcp_tool_with_timeouts};
pub(in crate::code_map) use self::daemon::discover_asset_bundle_excludes;

use std::time::Duration;

#[derive(Debug, Clone)]
pub(crate) struct McpToolOutput {
    pub(crate) text: String,
    pub(crate) stderr: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum McpCallError {
    /// Binary exited or emitted non-JSON-RPC on initialize; fall back to CLI.
    CliOnly { stderr: Vec<u8> },
    /// Hard wall-clock deadline expired; must not fall back silently.
    Timeout { timeout: Duration, cold: bool },
    /// Caller cancelled execution via `ToolContext.cancel`.
    Cancelled,
    /// Persistent MCP daemon returned an explicit JSON-RPC or tool-level error.
    Tool { message: String, stderr: Vec<u8> },
    /// Process spawn, broken pipe after retry, or protocol framing error.
    Io { message: String, stderr: Vec<u8> },
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use serde_json::json;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[tokio::test]
    async fn fake_mcp_daemon_reads_legend_once_and_reuses_process() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let counter_file = dir.path().join("spawns.log");
        let methods_file = dir.path().join("methods.log");
        let script = write_script(
            dir.path(),
            "fake-ripwire-mcp",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys

with open({counter:?}, "a") as f:
    f.write("spawn\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    with open({methods:?}, "a") as f:
        f.write(str(method) + "\n")
    rid = msg.get("id")
    if method == "initialize":
        resp = {{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}
        print(json.dumps(resp), flush=True)
    elif method == "resources/read":
        resp = {{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":"ripwire://legend-dict/full","text":"dict"}}]}} }}
        print(json.dumps(resp), flush=True)
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"]["arguments"]
        resp = {{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":f"ok:{{name}}:{{args.get('symbol','')}}"}}],"isError":False}}}}
        print(json.dumps(resp), flush=True)
"#,
                counter = counter_file.to_string_lossy().into_owned(),
                methods = methods_file.to_string_lossy().into_owned(),
            ),
        );

        let cancel = CancellationToken::new();
        let timeout = Duration::from_secs(5);
        let first = call_mcp_tool(
            &script,
            &root,
            &cancel,
            timeout,
            "find_symbol",
            &json!({ "symbol": "Alpha" }),
        )
        .await
        .unwrap();
        assert_eq!(first.text, "ok:find_symbol:Alpha");

        let second = call_mcp_tool(
            &script,
            &root,
            &cancel,
            timeout,
            "impact",
            &json!({ "symbol": "Beta" }),
        )
        .await
        .unwrap();
        assert_eq!(second.text, "ok:impact:Beta");

        let spawns = fs::read_to_string(&counter_file).unwrap();
        assert_eq!(spawns.lines().count(), 1, "daemon should be spawned once");
        let methods = fs::read_to_string(&methods_file).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            vec![
                "initialize",
                "notifications/initialized",
                "resources/read",
                "tools/call",
                "tools/call",
            ]
        );
    }

    #[tokio::test]
    async fn non_json_binary_detected_as_cli_only() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let script = write_script(
            dir.path(),
            "cli-only",
            "#!/usr/bin/env sh\necho 'not json rpc'\n",
        );

        let err = call_mcp_tool(
            &script,
            &root,
            &CancellationToken::new(),
            Duration::from_secs(5),
            "analyze",
            &json!({}),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, McpCallError::CliOnly { .. }),
            "unexpected error variant: {err:?}"
        );
    }

    #[tokio::test]
    async fn slow_mcp_binary_returns_timeout_and_drops_daemon() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let script = write_script(dir.path(), "slow-mcp", "#!/usr/bin/env sh\nsleep 2\n");

        let err = call_mcp_tool(
            &script,
            &root,
            &CancellationToken::new(),
            Duration::from_millis(80),
            "analyze",
            &json!({}),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, McpCallError::Timeout { cold: true, .. }));
    }

    #[tokio::test]
    async fn cold_vs_warm_timeout_selection_and_lock_queueing_preserves_warm_daemon() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let spawns_file = dir.path().join("spawns.log");
        let script = write_script(
            dir.path(),
            "phased-mcp",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys, time

with open({spawns:?}, "a") as f:
    f.write("spawn\n")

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
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":"ripwire://legend-dict/full","text":"dict"}}]}}}}), flush=True)
    elif method == "tools/call":
        args = msg["params"]["arguments"]
        delay = float(args.get("delay_s", 0))
        if delay > 0:
            time.sleep(delay)
        tag = args.get("tag", "ok")
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":f"ok:{{tag}}"}}],"isError":False}}}}), flush=True)
"#,
                spawns = spawns_file.to_string_lossy().into_owned(),
            ),
        );

        let cancel = CancellationToken::new();
        let warm_timeout = Duration::from_millis(800);
        let cold_timeout = Duration::from_millis(2_400);

        // 1. Cold start takes 1100ms (> warm_timeout 800ms, < cold_timeout 2400ms): MUST succeed!
        let cold_res = call_mcp_tool_with_timeouts(
            &script,
            &root,
            None,
            &cancel,
            warm_timeout,
            cold_timeout,
            "explore",
            &json!({ "delay_s": 1.10, "tag": "cold" }),
        )
        .await
        .expect("cold start must use cold_timeout");
        assert_eq!(cold_res.text, "ok:cold");

        // 2. Two concurrent warm calls each taking 450ms (combined 900ms > warm_timeout 800ms):
        // queued second caller must NOT eat its warm deadline while waiting on slot lock
        // and must NOT kill the warm daemon.
        let s1 = script.clone();
        let r1 = root.clone();
        let c1 = cancel.clone();
        let h1 = tokio::spawn(async move {
            call_mcp_tool_with_timeouts(
                &s1,
                &r1,
                None,
                &c1,
                warm_timeout,
                cold_timeout,
                "find_symbol",
                &json!({ "delay_s": 0.45, "tag": "w1" }),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let s2 = script.clone();
        let r2 = root.clone();
        let c2 = cancel.clone();
        let h2 = tokio::spawn(async move {
            call_mcp_tool_with_timeouts(
                &s2,
                &r2,
                None,
                &c2,
                warm_timeout,
                cold_timeout,
                "find_symbol",
                &json!({ "delay_s": 0.45, "tag": "w2" }),
            )
            .await
        });
        assert_eq!(h1.await.unwrap().expect("warm 1").text, "ok:w1");
        assert_eq!(h2.await.unwrap().expect("warm 2").text, "ok:w2");

        let spawns = fs::read_to_string(&spawns_file).unwrap();
        assert_eq!(
            spawns.lines().count(),
            1,
            "warm daemon must stay alive across queued concurrent calls"
        );

        // 3. A genuinely slow warm call (1100ms > warm_timeout 800ms) times out with cold=false.
        let err = call_mcp_tool_with_timeouts(
            &script,
            &root,
            None,
            &cancel,
            warm_timeout,
            cold_timeout,
            "find_symbol",
            &json!({ "delay_s": 1.10, "tag": "too-slow" }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, McpCallError::Timeout { cold: false, .. }),
            "expected warm timeout, got {err:?}"
        );
    }

    #[tokio::test]
    async fn daemon_only_emits_asset_excludes_when_real_js_bundles_exist() {
        let dir = TempDir::new().unwrap();
        let clean_root = dir.path().join("clean_repo");
        fs::create_dir_all(clean_root.join("static/assets")).unwrap();
        // Non-JS asset directory must not emit --exclude.
        fs::write(clean_root.join("static/assets/logo.png"), b"png").unwrap();
        assert!(discover_asset_bundle_excludes(&clean_root).is_empty());

        let bundle_root = dir.path().join("bundle_repo");
        fs::create_dir_all(bundle_root.join("crates/fud-webapp/static/assets")).unwrap();
        fs::create_dir_all(bundle_root.join("web/dist/assets")).unwrap();
        fs::write(
            bundle_root.join("crates/fud-webapp/static/assets/chart.min.js"),
            "console.log(1);",
        )
        .unwrap();
        fs::write(bundle_root.join("web/dist/assets/index.js.map"), "{}").unwrap();
        assert_eq!(
            discover_asset_bundle_excludes(&bundle_root),
            vec![
                "crates/fud-webapp/static/assets/".to_owned(),
                "web/dist/".to_owned(),
            ]
        );

        let argv_file = dir.path().join("daemon_argv.log");
        let script = write_script(
            dir.path(),
            "argv-mcp",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys

with open({argv:?}, "w") as f:
    f.write("\n".join(sys.argv[1:]) + "\n")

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
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":"ripwire://legend-dict/full","text":"dict"}}]}}}}), flush=True)
    elif method == "tools/call":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":"ok"}}],"isError":False}}}}), flush=True)
"#,
                argv = argv_file.to_string_lossy().into_owned(),
            ),
        );

        call_mcp_tool(
            &script,
            &bundle_root,
            &CancellationToken::new(),
            Duration::from_secs(5),
            "analyze",
            &json!({}),
        )
        .await
        .expect("mcp with excludes succeeds");
        let argv = fs::read_to_string(&argv_file).unwrap();
        assert!(
            argv.contains("--exclude=crates/fud-webapp/static/assets/"),
            "{argv}"
        );
        assert!(argv.contains("--exclude=web/dist/"), "{argv}");
    }
}
