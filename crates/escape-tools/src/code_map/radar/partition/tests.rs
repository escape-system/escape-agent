
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn parse_ripwire_partitions_splits_core_only_envelope() {
        let xml = r#"<ctx-partitions schema="ripwire.pack-task/v1" partitions="0" requested="2"><bundle role="core" symbols="2"><ctx task="a b"><sigs><d l="1" n="alpha" p="a.rs">pub fn alpha()</d><d l="1" n="beta" p="b.rs">pub fn beta()</d></sigs></ctx></bundle></ctx-partitions>"#;
        let parsed = parse_ripwire_partitions(xml, 2).expect("core-only partitions parse");
        assert_eq!(parsed.engine, "ripwire");
        assert_eq!(parsed.slices.len(), 2);
        assert_eq!(parsed.slices[0].files, vec!["a.rs"]);
        assert_eq!(parsed.slices[1].files, vec!["b.rs"]);
        assert!(parse_ripwire_partitions("not xml at all", 2).is_none());
    }

    #[test]
    fn condense_partition_task_preserves_short_and_compacts_long_prompts() {
        let short = "  Investigate `partition_task` timeout in `escape-tools`  ";
        assert_eq!(condense_partition_task(short), short.trim());

        let long = format!(
            "# Goal 1: Fix ripwire timeout and partition failures\n\n\
             Inspect `crates/escape-tools/src/code_map/ripwire_mcp/client.rs` and \
             `crates/escape-tools/src/code_map/radar/partition.rs` where `call_mcp_tool_with_scip` \
             and McpDaemon::spawn_and_init suffer from cold-start timeouts under load.\n\n\
             Additional prose explaining background context across many paragraphs: {}\n\
             Also check KeyHealthTool and `crates/fud-webapp/static/assets` exclusions.",
            "repeated explanation words ".repeat(40)
        );
        assert!(long.chars().count() > 1_000);
        let condensed = condense_partition_task(&long);
        assert!(
            condensed.chars().count() <= CONDENSED_PARTITION_TASK_MAX_CHARS,
            "condensed task exceeded budget ({}): {condensed}",
            condensed.chars().count()
        );
        assert!(
            condensed.contains("Fix ripwire timeout"),
            "missing summary prefix: {condensed}"
        );
        assert!(
            condensed.contains("crates/escape-tools/src/code_map/ripwire_mcp/client.rs"),
            "missing backticked path: {condensed}"
        );
        assert!(
            condensed.contains("call_mcp_tool_with_scip"),
            "missing symbol identifier: {condensed}"
        );

        // Multi-byte UTF-8 prompt never panics on char boundaries.
        let unicode_long = format!("Éxplore résumé {}", "日本語テスト ".repeat(80));
        let unicode_condensed = condense_partition_task(&unicode_long);
        assert!(unicode_condensed.chars().count() <= CONDENSED_PARTITION_TASK_MAX_CHARS);
    }

    #[cfg(unix)]
    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn single_flight_dedups_concurrent_partition_task_calls() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let calls_log = dir.path().join("explore_calls.log");
        let script = write_exec_script(
            dir.path(),
            "fake-ripwire-sf",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys, time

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
        time.sleep(0.15)
        with open({calls_log:?}, "a") as f:
            f.write(msg["params"]["name"] + "\n")
        txt = '<ctx-partitions><bundle role="core"><d l="1" n="Core" p="core.rs:1"/></bundle><bundle role="partition" i="0"><d l="1" n="A" p="a.rs:1"/></bundle><bundle role="partition" i="1"><d l="1" n="B" p="b.rs:1"/></bundle></ctx-partitions>'
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":txt}}],"isError":False}}}}), flush=True)
"#,
                calls_log = calls_log.to_string_lossy().into_owned(),
            ),
        );

        let ctx = ToolContext {
            session_id: "ses_sf".to_owned(),
            directory: root.clone(),
            cwd: root.clone(),
            cancel: None,
            whole_read: false,
        };
        let task = format!("single-flight-task-{}", crate::util::unique());
        let mut handles = Vec::new();
        for _ in 0..4 {
            let script = script.clone();
            let ctx = ctx.clone();
            let root = root.clone();
            let task = task.clone();
            handles.push(tokio::spawn(async move {
                partition_task_with_binary(
                    &script,
                    &ctx,
                    &root,
                    &task,
                    2,
                    1200,
                    PrecisionMode::Fast,
                )
                .await
            }));
        }
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.await.unwrap().expect("partition succeeds"));
        }
        assert_eq!(results.len(), 4);
        for res in &results {
            assert_eq!(res.slices.len(), 2);
            assert_eq!(res.slices[0].files, vec!["a.rs"]);
            assert_eq!(res.slices[1].files, vec!["b.rs"]);
        }
        let call_lines = fs::read_to_string(&calls_log).unwrap();
        assert_eq!(
            call_lines.lines().count(),
            1,
            "4 concurrent identical partition calls must coalesce to 1 RPC: {call_lines}"
        );
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        let key = PartitionCacheKey {
            root: canonical,
            task,
            partitions: 2,
        };
        assert!(
            !in_flight_partitions()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&key),
            "in-flight entry must be cleaned up after completion"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn partition_falls_back_to_cli_when_binary_is_cli_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("repo_cli");
        fs::create_dir_all(root.join("static/assets")).unwrap();
        fs::write(root.join("static/assets/bundle.min.js"), "console.log(1);").unwrap();
        let argv_log = dir.path().join("cli_argv.log");
        let script = write_exec_script(
            dir.path(),
            "cli-only-partition",
            &format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--mcp" ]; then
    echo "not json rpc"
    exit 0
  fi
done
printf '%s\n' "$@" > {argv_log:?}
printf '<ctx-partitions><bundle role="core"><d l="1" n="Core" p="lib.rs:1"/></bundle><bundle role="partition" i="0"><d l="1" n="Alpha" p="a.rs:1"/></bundle><bundle role="partition" i="1"><d l="1" n="Beta" p="b.rs:1"/></bundle></ctx-partitions>\n'
"#,
                argv_log = argv_log.to_string_lossy().into_owned(),
            ),
        );

        let ctx = ToolContext {
            session_id: "ses_cli_fb".to_owned(),
            directory: root.clone(),
            cwd: root.clone(),
            cancel: None,
            whole_read: false,
        };
        let task = format!("cli-fallback-task-{}", crate::util::unique());
        let parsed =
            partition_task_with_binary(&script, &ctx, &root, &task, 2, 1500, PrecisionMode::Fast)
                .await
                .expect("CLI fallback succeeds");
        assert_eq!(parsed.slices.len(), 2);
        let argv = fs::read_to_string(&argv_log).unwrap();
        assert!(argv.contains(&format!("--pack-task={task}")), "{argv}");
        assert!(argv.contains("--partition=2"), "{argv}");
        assert!(argv.contains("--token-budget=1500"), "{argv}");
        assert!(argv.contains("--exclude=static/assets/"), "{argv}");
    }
}
